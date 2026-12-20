mod proxy_intent;
pub use proxy_intent::resolve_runtime_system_proxy_intent;
pub const SYSTEM_PROXY_INTENT_REVISION_ENV: &str = "BIFROST_SYSTEM_PROXY_INTENT_REVISION_INTERNAL";

use std::fs::OpenOptions;
use std::path::PathBuf;

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::config::get_bifrost_dir;

/// A conservative observation of a recorded runtime process identity.
///
/// Lifecycle recovery must distinguish a process that is definitely gone from
/// one that merely cannot be inspected. The latter must never trigger a proxy
/// cleanup or replacement runtime on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessIdentityStatus {
    /// The recorded PID is still present and does not appear to have been reused.
    Alive,
    /// The operating system definitively reported that the PID no longer exists.
    Exited,
    /// The PID exists but belongs to a different process instance.
    Reused,
    /// The process could not be inspected conclusively (for example, permissions).
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStartMode {
    Foreground,
    Daemon,
    Desktop,
    #[default]
    Unknown,
}

impl RuntimeStartMode {
    pub fn is_restartable(self) -> bool {
        matches!(self, Self::Daemon)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub pid: u32,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub socks5_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub started_at_ms: Option<u64>,
    #[serde(rename = "runtime_start_mode", alias = "start_mode", default)]
    pub start_mode: RuntimeStartMode,
    #[serde(default)]
    pub restartable_runtime: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub binary_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub system_proxy_enabled: Option<bool>,
    /// Config intent revision captured with the startup override.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub system_proxy_config_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub system_proxy_bypass: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub health_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listener_mode: Option<bifrost_storage::ListenerMode>,
}

#[derive(Debug, Deserialize)]
struct AdminRuntimeOverview {
    server: AdminRuntimeServer,
    system: AdminRuntimeSystem,
}

#[derive(Debug, Deserialize)]
struct AdminRuntimeServer {
    port: u16,
}

#[derive(Debug, Deserialize)]
struct AdminRuntimeSystem {
    pid: u32,
    uptime_secs: u64,
    version: String,
    #[serde(default)]
    data_dir_fingerprint: Option<String>,
}

impl RuntimeInfo {
    pub fn new(
        pid: u32,
        port: u16,
        socks5_port: Option<u16>,
        host: Option<String>,
        start_mode: RuntimeStartMode,
    ) -> Self {
        Self {
            pid,
            port,
            socks5_port,
            host,
            started_at_ms: bifrost_core::current_process_start_time_ms(),
            start_mode,
            restartable_runtime: start_mode.is_restartable(),
            binary_path: std::env::current_exe().ok(),
            system_proxy_enabled: None,
            system_proxy_config_revision: None,
            system_proxy_bypass: None,
            health_port: None,
            listener_mode: None,
        }
    }

    pub fn restartable_daemon(&self) -> bool {
        self.restartable_runtime && self.start_mode.is_restartable()
    }

    pub fn with_system_proxy(mut self, enabled: bool, bypass: impl Into<String>) -> Self {
        self.system_proxy_enabled = Some(enabled);
        self.system_proxy_bypass = Some(bypass.into());
        self
    }

    pub fn with_system_proxy_config_revision(mut self, revision: u64) -> Self {
        self.system_proxy_config_revision = Some(revision);
        self
    }

    pub fn with_listener_mode(mut self, mode: Option<bifrost_storage::ListenerMode>) -> Self {
        self.listener_mode = mode;
        self
    }
    pub fn with_health_port(mut self, health_port: u16) -> Self {
        self.health_port = Some(health_port);
        self
    }
}

pub fn runtime_is_live_desktop_owned(
    runtime: &RuntimeInfo,
    process_running: bool,
    observed_started_at_ms: Option<u64>,
) -> bool {
    runtime.start_mode == RuntimeStartMode::Desktop
        && process_running
        && !matches!(
            bifrost_core::start_times_match(runtime.started_at_ms, observed_started_at_ms),
            bifrost_core::StartTimeMatch::Mismatch { .. }
        )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeSystemProxySnapshot {
    pub bypass: String,
}

pub fn runtime_system_proxy_host(runtime_host: Option<&str>) -> &str {
    match runtime_host {
        Some("0.0.0.0") | Some("[::]") | Some("::") | None | Some("") => "127.0.0.1",
        Some(host) => host,
    }
}

pub fn capture_runtime_system_proxy_snapshot(
    runtime_info: Option<&RuntimeInfo>,
) -> Option<RuntimeSystemProxySnapshot> {
    let runtime_info = runtime_info?;
    if !bifrost_core::SystemProxyManager::is_supported() {
        return None;
    }

    let current = bifrost_core::SystemProxyManager::get_current().ok()?;
    let runtime_host = runtime_system_proxy_host(runtime_info.host.as_deref());
    let runtime_port = runtime_info.port;
    let current_matches_runtime = current.target_matches(runtime_host, runtime_port);
    let any_service_matches_runtime = if current_matches_runtime {
        true
    } else {
        bifrost_core::SystemProxyManager::any_service_proxy_matches(runtime_host, runtime_port)
            .unwrap_or(false)
    };

    if !any_service_matches_runtime {
        return None;
    }

    Some(RuntimeSystemProxySnapshot {
        bypass: current.bypass,
    })
}

pub fn get_pid_file() -> bifrost_core::Result<PathBuf> {
    Ok(get_bifrost_dir()?.join("bifrost.pid"))
}

pub fn get_runtime_file() -> bifrost_core::Result<PathBuf> {
    Ok(get_bifrost_dir()?.join("runtime.json"))
}

fn with_runtime_marker_lock<T>(
    operation: impl FnOnce() -> bifrost_core::Result<T>,
) -> bifrost_core::Result<T> {
    let lock_path = get_bifrost_dir()?.join("runtime.lock");
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    lock.lock_exclusive()?;
    let result = operation();
    let unlock_result = FileExt::unlock(&lock);
    result.and_then(|value| {
        unlock_result?;
        Ok(value)
    })
}

pub fn read_pid() -> Option<u32> {
    if let Some(info) = read_runtime_info() {
        return Some(info.pid);
    }
    let pid_file = get_pid_file().ok()?;
    std::fs::read_to_string(&pid_file)
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

pub fn read_runtime_info() -> Option<RuntimeInfo> {
    let runtime_file = get_runtime_file().ok()?;
    let content = std::fs::read_to_string(&runtime_file).ok()?;
    serde_json::from_str(&content).ok()
}

pub fn read_runtime_port() -> Option<u16> {
    read_runtime_info().map(|info| info.port)
}

fn runtime_info_from_admin_overview(
    requested_port: u16,
    overview: AdminRuntimeOverview,
    listener_pid: Option<u32>,
    expected_data_dir_fingerprint: Option<&str>,
) -> Option<RuntimeInfo> {
    if overview.server.port != requested_port
        || overview.system.pid == 0
        || overview.system.version.trim().is_empty()
        || listener_pid.is_some_and(|pid| pid != overview.system.pid)
        || expected_data_dir_fingerprint.is_some_and(|expected| {
            overview.system.data_dir_fingerprint.as_deref() != Some(expected)
        })
    {
        return None;
    }

    let started_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| {
            (duration.as_millis() as u64)
                .saturating_sub(overview.system.uptime_secs.saturating_mul(1000))
        });

    // Rounded Admin uptime is not a safe identity for restart signals.
    #[cfg(target_os = "macos")]
    let started_at_ms = listener_pid
        .and_then(bifrost_core::get_process_start_time_ms)
        .or(started_at_ms);
    Some(RuntimeInfo {
        pid: overview.system.pid,
        port: requested_port,
        socks5_port: None,
        host: Some("127.0.0.1".to_string()),
        started_at_ms,
        start_mode: RuntimeStartMode::Unknown,
        restartable_runtime: false,
        binary_path: None,
        system_proxy_enabled: None,
        system_proxy_config_revision: None,
        system_proxy_bypass: None,
        health_port: None,
        listener_mode: None,
    })
}

fn preserve_recorded_runtime_metadata(
    mut discovered: RuntimeInfo,
    recorded: Option<&RuntimeInfo>,
) -> RuntimeInfo {
    let Some(recorded) = recorded
        .filter(|recorded| recorded.port == discovered.port && recorded.pid == discovered.pid)
    else {
        return discovered;
    };

    discovered.socks5_port = recorded.socks5_port;
    discovered.host = recorded.host.clone().or(discovered.host);
    discovered.listener_mode = recorded.listener_mode;
    discovered.start_mode = recorded.start_mode;
    discovered.restartable_runtime = recorded.restartable_runtime;
    discovered.binary_path = recorded.binary_path.clone();
    discovered.system_proxy_enabled = recorded.system_proxy_enabled;
    discovered.system_proxy_config_revision = recorded.system_proxy_config_revision;
    discovered.system_proxy_bypass = recorded.system_proxy_bypass.clone();
    discovered.health_port = recorded.health_port;
    discovered
}

/// Discover a live Bifrost listener when local runtime metadata is missing or
/// stale.
///
/// The probe is deliberately fail-closed: the Admin overview must identify the
/// requested port and a non-zero PID, and when the platform can resolve the
/// listening process its PID must match the Admin response. A successful
/// loopback response is itself the liveness proof when the caller cannot query
/// the service process because of OS permissions or PID namespaces. This prevents
/// `start --yes` from treating an already-running Bifrost as an arbitrary port
/// owner and terminating it.
fn probe_bifrost_runtime(port: u16) -> Option<(RuntimeInfo, Option<String>)> {
    let url = format!("http://127.0.0.1:{port}/_bifrost/api/system/overview");
    let response = bifrost_core::direct_ureq_agent_builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .get(&url)
        .call()
        .ok()?;
    let overview = response.into_json::<AdminRuntimeOverview>().ok()?;
    let data_dir_fingerprint = overview.system.data_dir_fingerprint.clone();
    let listener_pid = find_process_on_port(port).map(|process| process.pid);
    let runtime = runtime_info_from_admin_overview(port, overview, listener_pid, None)?;
    Some((runtime, data_dir_fingerprint))
}

/// Discover a live Bifrost listener owned by the active data directory.
///
/// Missing identity metadata is rejected. This is intentionally stricter than
/// merely proving that the port speaks the Bifrost Admin protocol: lifecycle
/// commands must never stop or adopt an instance from another profile.
pub fn discover_bifrost_runtime(port: u16) -> Option<RuntimeInfo> {
    let expected = bifrost_storage::data_dir_fingerprint();
    let (runtime, observed) = probe_bifrost_runtime(port)?;
    (observed.as_deref() == Some(expected.as_str())).then_some(runtime)
}

/// Observe any Bifrost listener without granting lifecycle ownership.
///
/// This is only suitable for detecting that a conflicting port belongs to a
/// Bifrost instance. Callers must not write markers or stop the returned PID.
pub fn discover_any_bifrost_runtime(port: u16) -> Option<RuntimeInfo> {
    probe_bifrost_runtime(port).map(|(runtime, _)| runtime)
}

/// Recover lifecycle metadata from a live Bifrost listener when the marker
/// files are missing or stale. A healthy recorded runtime remains
/// authoritative; otherwise the requested listener must pass the same
/// fail-closed Admin/PID identity checks used by `status` and `start`.
pub fn recover_bifrost_runtime(port: u16) -> Option<RuntimeInfo> {
    resolve_bifrost_runtime(port, true)
}

/// Rechecking a scheduled macOS restart must not adopt a replacement runtime
/// by repairing stale metadata in the detached worker.
pub(crate) fn resolve_bifrost_runtime(port: u16, repair: bool) -> Option<RuntimeInfo> {
    let recorded = read_runtime_info();
    if let Some(recorded) = recorded.as_ref() {
        if inspect_process_identity(recorded.pid, recorded.started_at_ms)
            == ProcessIdentityStatus::Alive
        {
            if let Some((observed, observed_fingerprint)) = probe_bifrost_runtime(recorded.port) {
                let expected_fingerprint = bifrost_storage::data_dir_fingerprint();
                let identity_matches = observed_fingerprint
                    .as_deref()
                    .is_none_or(|value| value == expected_fingerprint);
                if observed.pid == recorded.pid && identity_matches {
                    return Some(recorded.clone());
                }
            }
        }
    }

    let discovered =
        preserve_recorded_runtime_metadata(discover_bifrost_runtime(port)?, recorded.as_ref());
    if !repair {
        return Some(discovered);
    }
    if let Err(error) = write_runtime_info(&discovered) {
        tracing::warn!(
            target: "bifrost_cli::process",
            pid = discovered.pid,
            port = discovered.port,
            error = %error,
            "discovered live Bifrost runtime but failed to repair lifecycle markers"
        );
    }
    Some(discovered)
}

fn write_pid_unlocked(pid: u32) -> bifrost_core::Result<()> {
    let pid_file = get_pid_file()?;
    if let Some(parent) = pid_file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&pid_file, pid.to_string())?;
    Ok(())
}

pub fn write_runtime_info(info: &RuntimeInfo) -> bifrost_core::Result<()> {
    write_runtime_info_guarded(info, || Ok(true)).map(|_| ())
}

/// Check and publish under the same runtime marker lock as normal startup.
pub(crate) fn write_runtime_info_guarded(
    info: &RuntimeInfo,
    current: impl FnOnce() -> bifrost_core::Result<bool>,
) -> bifrost_core::Result<bool> {
    let written = with_runtime_marker_lock(|| {
        if !current()? {
            return Ok(false);
        }
        let runtime_file = get_runtime_file()?;
        if let Some(parent) = runtime_file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(info).map_err(std::io::Error::other)?;
        std::fs::write(&runtime_file, json)?;
        write_pid_unlocked(info.pid)?;
        Ok(true)
    })?;
    if written {
        persist_runtime_lifecycle_diagnostics(info);
    }
    Ok(written)
}

fn persist_runtime_lifecycle_diagnostics(info: &RuntimeInfo) {
    let Ok(data_dir) = get_bifrost_dir() else {
        return;
    };
    // Keep diagnostics observational. Migrating ownership here could block
    // restart publication on the system-proxy mutation lock.
    let ownership_generation = bifrost_core::SystemProxyManager::new(data_dir.clone())
        .read_managed_ownership()
        .ok()
        .flatten()
        .map(|ownership| ownership.generation);
    if let Err(error) = bifrost_core::update_system_proxy_owner_state(&data_dir, |state| {
        state.ownership_generation = ownership_generation.clone();
        state.pid = Some(info.pid);
        state.started_at_ms = info.started_at_ms;
        state.runtime_start_mode = Some(format!("{:?}", info.start_mode).to_ascii_lowercase());
        state.restartable_runtime = info.restartable_runtime;
        state.listener_addr = Some(format!(
            "{}:{}",
            runtime_system_proxy_host(info.host.as_deref()),
            info.port
        ));
        state.health_port = info.health_port;
        state.phase = Some("running".into());
        state.last_action = Some("runtime_marker_written".into());
        state.last_error = None;
    }) {
        tracing::warn!(error = %error, "failed to persist runtime owner diagnostics");
    }

    let mut event =
        bifrost_core::SystemProxyLifecycleEvent::new("runtime_marker_written", "runtime");
    event.new_pid = Some(info.pid);
    event.ownership_generation = ownership_generation;
    if let Err(error) = bifrost_core::append_system_proxy_event(&data_dir, &event) {
        tracing::warn!(error = %error, "failed to persist runtime lifecycle event");
    }
}

pub fn remove_pid(expected_pid: u32) -> bifrost_core::Result<bool> {
    with_runtime_marker_lock(|| {
        let pid_file = get_pid_file()?;
        let runtime_file = get_runtime_file()?;

        remove_runtime_markers_at(&pid_file, &runtime_file, expected_pid)
    })
}

fn remove_runtime_markers_at(
    pid_file: &std::path::Path,
    runtime_file: &std::path::Path,
    expected_pid: u32,
) -> bifrost_core::Result<bool> {
    let pid_marker_matches = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .is_some_and(|pid| pid == expected_pid);
    let runtime_marker_matches = std::fs::read_to_string(runtime_file)
        .ok()
        .and_then(|value| serde_json::from_str::<RuntimeInfo>(&value).ok())
        .is_some_and(|runtime| runtime.pid == expected_pid);

    if !pid_marker_matches && !runtime_marker_matches {
        return Ok(false);
    }

    if pid_marker_matches && pid_file.exists() {
        std::fs::remove_file(pid_file)?;
    }
    if runtime_marker_matches && runtime_file.exists() {
        std::fs::remove_file(runtime_file)?;
    }
    Ok(true)
}

#[cfg(unix)]
pub fn is_process_running(pid: u32) -> bool {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    let p = Pid::from_raw(pid as i32);
    if kill(p, None).is_err() {
        return false;
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{}/stat", pid)) {
            if let Some(state_start) = stat.rfind(')') {
                let after_comm = &stat[state_start + 1..];
                let state = after_comm.trim_start().chars().next().unwrap_or(' ');
                if state == 'Z' {
                    return false;
                }
            }
        }
    }

    #[cfg(not(target_os = "linux"))]
    {
        if let Ok(output) = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
        {
            if output.status.success() {
                let stat = String::from_utf8_lossy(&output.stdout);
                if stat.trim_start().starts_with('Z') {
                    return false;
                }
            }
        }
    }

    true
}

/// Inspect a process instance without treating an inconclusive OS lookup as an
/// exit. This is intentionally separate from [`is_process_running`]: callers
/// that modify system proxy state need a stronger signal than a boolean probe.
#[cfg(unix)]
pub fn inspect_process_identity(
    pid: u32,
    recorded_started_at_ms: Option<u64>,
) -> ProcessIdentityStatus {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    if pid == 0 || pid > libc::pid_t::MAX as u32 {
        return ProcessIdentityStatus::Unknown;
    }

    match kill(Pid::from_raw(pid as i32), None) {
        Ok(()) => {}
        Err(Errno::ESRCH) => return ProcessIdentityStatus::Exited,
        Err(Errno::EPERM) => return ProcessIdentityStatus::Unknown,
        Err(_) => return ProcessIdentityStatus::Unknown,
    }

    match bifrost_core::start_times_match(
        recorded_started_at_ms,
        bifrost_core::get_process_start_time_ms(pid),
    ) {
        bifrost_core::StartTimeMatch::Mismatch { .. } => ProcessIdentityStatus::Reused,
        bifrost_core::StartTimeMatch::Match | bifrost_core::StartTimeMatch::Unknown => {
            ProcessIdentityStatus::Alive
        }
    }
}

/// Windows' existing process-handle check is used as a conservative fallback.
/// A failed handle lookup can be caused by access restrictions, so only the
/// explicit "invalid PID" error is treated as an exit.
#[cfg(windows)]
pub fn inspect_process_identity(
    pid: u32,
    recorded_started_at_ms: Option<u64>,
) -> ProcessIdentityStatus {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return ProcessIdentityStatus::Unknown;
    }

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
            ProcessIdentityStatus::Exited
        } else {
            ProcessIdentityStatus::Unknown
        };
    }

    let mut exit_code = 0_u32;
    let query_succeeded = unsafe { GetExitCodeProcess(handle, &mut exit_code) } != 0;
    unsafe {
        CloseHandle(handle);
    }
    if !query_succeeded {
        return ProcessIdentityStatus::Unknown;
    }
    if exit_code != STILL_ACTIVE as u32 {
        return ProcessIdentityStatus::Exited;
    }

    match bifrost_core::start_times_match(
        recorded_started_at_ms,
        bifrost_core::get_process_start_time_ms(pid),
    ) {
        bifrost_core::StartTimeMatch::Mismatch { .. } => ProcessIdentityStatus::Reused,
        bifrost_core::StartTimeMatch::Match | bifrost_core::StartTimeMatch::Unknown => {
            ProcessIdentityStatus::Alive
        }
    }
}

#[cfg(all(not(unix), not(windows)))]
pub fn inspect_process_identity(
    _pid: u32,
    _recorded_started_at_ms: Option<u64>,
) -> ProcessIdentityStatus {
    ProcessIdentityStatus::Unknown
}

#[cfg(test)]
fn classify_process_identity_from_probe(
    pid_exists: Result<(), i32>,
    process_not_found_error: i32,
    start_time_match: bifrost_core::StartTimeMatch,
) -> ProcessIdentityStatus {
    match pid_exists {
        Ok(()) => match start_time_match {
            bifrost_core::StartTimeMatch::Mismatch { .. } => ProcessIdentityStatus::Reused,
            bifrost_core::StartTimeMatch::Match | bifrost_core::StartTimeMatch::Unknown => {
                ProcessIdentityStatus::Alive
            }
        },
        Err(code) if code == process_not_found_error => ProcessIdentityStatus::Exited,
        Err(_) => ProcessIdentityStatus::Unknown,
    }
}

#[cfg(windows)]
pub fn is_process_running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }

    let mut exit_code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };

    unsafe {
        CloseHandle(handle);
    }

    ok != 0 && exit_code == STILL_ACTIVE as u32
}

#[cfg(all(not(unix), not(windows)))]
pub fn is_process_running(_pid: u32) -> bool {
    false
}

#[derive(Debug)]
pub struct PortProcessInfo {
    pub pid: u32,
    pub name: String,
}

#[cfg(unix)]
pub fn find_process_on_port(port: u16) -> Option<PortProcessInfo> {
    let output = std::process::Command::new("lsof")
        .args(["-i", &format!("TCP:{}", port), "-sTCP:LISTEN", "-n", "-P"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let name = parts[0].to_string();
            if let Ok(pid) = parts[1].parse::<u32>() {
                return Some(PortProcessInfo { pid, name });
            }
        }
    }
    None
}

/// Block until `port` is bindable on both `0.0.0.0` and `127.0.0.1` for TCP and
/// UDP, or `budget` elapses. Returns `true` if released within budget.
///
/// Used on both Unix and Windows: after a daemon is stopped, the OS does not
/// release the listening socket instantaneously, so a fresh daemon that binds
/// immediately can fail (EADDRINUSE on Unix / WSAEADDRINUSE on Windows). The
/// Windows can retain an exclusive bind reservation after the owning process
/// has disappeared. In that case two consecutive process-table snapshots with
/// no TCP listener or UDP owner are accepted as proof that a restart is safe.
#[cfg(any(unix, windows))]
pub fn wait_for_port_released(port: u16, budget: std::time::Duration) -> bool {
    use std::net::{SocketAddr, TcpListener, UdpSocket};
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + budget;
    let any: SocketAddr = ([0, 0, 0, 0], port).into();
    let lo: SocketAddr = ([127, 0, 0, 1], port).into();
    #[cfg(windows)]
    let mut consecutive_no_owner = 0_u8;

    while Instant::now() < deadline {
        let tcp_any_ok = TcpListener::bind(any).is_ok();
        let tcp_lo_ok = TcpListener::bind(lo).is_ok();
        let udp_any_ok = UdpSocket::bind(any).is_ok();
        let udp_lo_ok = UdpSocket::bind(lo).is_ok();
        if tcp_any_ok && tcp_lo_ok && udp_any_ok && udp_lo_ok {
            return true;
        }

        #[cfg(windows)]
        {
            if matches!(query_process_on_port_windows(port), Ok(None)) {
                consecutive_no_owner += 1;
                if consecutive_no_owner >= 2 {
                    return true;
                }
            } else {
                consecutive_no_owner = 0;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[cfg(windows)]
fn query_process_on_port_windows(port: u16) -> std::io::Result<Option<PortProcessInfo>> {
    let output = std::process::Command::new("netstat")
        .args(["-ano"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "netstat exited with {}",
            output.status
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let port_str = format!(":{}", port);
    for line in stdout.lines() {
        let trimmed = line.trim();
        let is_tcp_listener = trimmed.starts_with("TCP") && trimmed.contains("LISTENING");
        let is_udp_socket = trimmed.starts_with("UDP");
        if !is_tcp_listener && !is_udp_socket {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if is_tcp_listener && parts.len() >= 5 {
            let local_addr = parts[1];
            if local_addr.ends_with(&port_str) {
                if let Ok(pid) = parts[4].parse::<u32>() {
                    let name = get_process_name_windows(pid).unwrap_or_default();
                    return Ok(Some(PortProcessInfo { pid, name }));
                }
            }
        } else if is_udp_socket && parts.len() >= 4 {
            let local_addr = parts[1];
            if local_addr.ends_with(&port_str) {
                if let Ok(pid) = parts[3].parse::<u32>() {
                    let name = get_process_name_windows(pid).unwrap_or_default();
                    return Ok(Some(PortProcessInfo { pid, name }));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(windows)]
pub fn find_process_on_port(port: u16) -> Option<PortProcessInfo> {
    query_process_on_port_windows(port).ok().flatten()
}

#[cfg(windows)]
fn get_process_name_windows(pid: u32) -> Option<String> {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid), "/FO", "CSV", "/NH"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().next()?;
    let name = line.split(',').next()?.trim_matches('"').to_string();
    if name.is_empty() || name.contains("INFO:") {
        return None;
    }
    Some(name)
}

#[cfg(all(not(unix), not(windows)))]
pub fn find_process_on_port(_port: u16) -> Option<PortProcessInfo> {
    None
}

#[cfg(unix)]
pub fn kill_process_by_pid(pid: u32) -> bool {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let p = Pid::from_raw(pid as i32);
    if kill(p, Signal::SIGTERM).is_err() {
        return false;
    }

    for _ in 0..50 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !is_process_running(pid) {
            return true;
        }
    }

    let _ = kill(p, Signal::SIGKILL);
    std::thread::sleep(std::time::Duration::from_millis(200));
    !is_process_running(pid)
}

#[cfg(windows)]
pub fn kill_process_by_pid(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    let handle = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return false;
    }

    let terminated = unsafe { TerminateProcess(handle, 1) };
    if terminated != 0 {
        unsafe {
            WaitForSingleObject(handle, 5000);
        }
    }
    unsafe {
        CloseHandle(handle);
    }

    terminated != 0
}

#[cfg(all(not(unix), not(windows)))]
pub fn kill_process_by_pid(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_diagnostics_tolerate_unwritable_data_path() {
        const MARKER: &str = "BIFROST_PROCESS_DIAGNOSTICS_FAILURE_CHILD";
        if std::env::var_os(MARKER).is_none() {
            let status = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .arg("--exact")
            .arg("process::tests::lifecycle_diagnostics_tolerate_unwritable_data_path")
            .arg("--nocapture")
            .env(MARKER, "1")
            .status()
            .expect("run isolated diagnostics failure test");
            assert!(status.success());
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let blocked = temp.path().join("not-a-directory");
        std::fs::write(&blocked, b"file").unwrap();
        std::env::set_var("BIFROST_DATA_DIR", &blocked);
        let info = RuntimeInfo::new(
            std::process::id(),
            9900,
            None,
            Some("127.0.0.1".into()),
            RuntimeStartMode::Daemon,
        );
        persist_runtime_lifecycle_diagnostics(&info);
    }

    #[test]
    fn process_identity_classification_only_treats_esrch_as_definite_exit() {
        assert_eq!(
            classify_process_identity_from_probe(
                Err(404),
                404,
                bifrost_core::StartTimeMatch::Unknown
            ),
            ProcessIdentityStatus::Exited
        );
        assert_eq!(
            classify_process_identity_from_probe(
                Err(403),
                404,
                bifrost_core::StartTimeMatch::Unknown
            ),
            ProcessIdentityStatus::Unknown
        );
        assert_eq!(
            classify_process_identity_from_probe(
                Ok(()),
                404,
                bifrost_core::StartTimeMatch::Mismatch {
                    recorded: 10,
                    observed: 20
                }
            ),
            ProcessIdentityStatus::Reused
        );
        assert_eq!(
            classify_process_identity_from_probe(
                Ok(()),
                404,
                bifrost_core::StartTimeMatch::Unknown
            ),
            ProcessIdentityStatus::Alive
        );
    }

    #[test]
    fn runtime_system_proxy_host_maps_wildcard_listeners_to_loopback() {
        assert_eq!(runtime_system_proxy_host(Some("0.0.0.0")), "127.0.0.1");
        assert_eq!(runtime_system_proxy_host(Some("[::]")), "127.0.0.1");
        assert_eq!(runtime_system_proxy_host(Some("::")), "127.0.0.1");
        assert_eq!(runtime_system_proxy_host(Some("")), "127.0.0.1");
        assert_eq!(runtime_system_proxy_host(None), "127.0.0.1");
        assert_eq!(
            runtime_system_proxy_host(Some("192.168.1.20")),
            "192.168.1.20"
        );
    }

    #[test]
    fn admin_runtime_overview_requires_matching_port_pid_and_version() {
        let current_pid = std::process::id();
        let overview = AdminRuntimeOverview {
            server: AdminRuntimeServer { port: 18888 },
            system: AdminRuntimeSystem {
                pid: current_pid,
                uptime_secs: 12,
                version: "0.0.test".to_string(),
                data_dir_fingerprint: Some("same-data-dir".to_string()),
            },
        };

        let runtime = runtime_info_from_admin_overview(
            18888,
            overview,
            Some(current_pid),
            Some("same-data-dir"),
        )
        .expect("matching Bifrost overview should be accepted");

        assert_eq!(runtime.pid, current_pid);
        assert_eq!(runtime.port, 18888);
        assert_eq!(runtime.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(runtime.start_mode, RuntimeStartMode::Unknown);
        assert!(!runtime.restartable_runtime);
    }

    #[test]
    fn recovered_runtime_preserves_matching_process_lifecycle_metadata() {
        let recorded = RuntimeInfo {
            pid: 42,
            port: 18888,
            socks5_port: Some(18889),
            host: Some("0.0.0.0".to_string()),
            started_at_ms: Some(100),
            start_mode: RuntimeStartMode::Desktop,
            restartable_runtime: false,
            binary_path: Some(PathBuf::from("/Applications/Bifrost.app/bifrost")),
            system_proxy_enabled: Some(true),
            system_proxy_config_revision: Some(42),
            system_proxy_bypass: Some("localhost".to_string()),
            health_port: Some(18890),
            listener_mode: None,
        };
        let discovered = RuntimeInfo {
            pid: 42,
            port: 18888,
            socks5_port: None,
            host: Some("127.0.0.1".to_string()),
            started_at_ms: Some(200),
            start_mode: RuntimeStartMode::Unknown,
            restartable_runtime: false,
            binary_path: None,
            system_proxy_enabled: None,
            system_proxy_config_revision: None,
            system_proxy_bypass: None,
            health_port: None,
            listener_mode: None,
        };

        let recovered = preserve_recorded_runtime_metadata(discovered, Some(&recorded));

        assert_eq!(recovered.pid, 42);
        assert_eq!(recovered.started_at_ms, Some(200));
        assert_eq!(recovered.start_mode, RuntimeStartMode::Desktop);
        assert_eq!(recovered.host.as_deref(), Some("0.0.0.0"));
        assert_eq!(recovered.socks5_port, Some(18889));
        assert_eq!(recovered.health_port, Some(18890));
        assert_eq!(recovered.system_proxy_enabled, Some(true));
        assert_eq!(recovered.system_proxy_config_revision, Some(42));
    }

    #[test]
    fn recovered_runtime_does_not_copy_metadata_from_another_port() {
        let recorded = RuntimeInfo::new(
            41,
            18889,
            None,
            Some("0.0.0.0".to_string()),
            RuntimeStartMode::Desktop,
        );
        let discovered = RuntimeInfo::new(
            42,
            18888,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Unknown,
        );

        let recovered = preserve_recorded_runtime_metadata(discovered, Some(&recorded));

        assert_eq!(recovered.pid, 42);
        assert_eq!(recovered.start_mode, RuntimeStartMode::Unknown);
        assert_eq!(recovered.host.as_deref(), Some("127.0.0.1"));
    }

    #[test]
    fn recovered_runtime_does_not_copy_metadata_from_replaced_process() {
        let recorded = RuntimeInfo::new(
            41,
            18888,
            None,
            Some("0.0.0.0".to_string()),
            RuntimeStartMode::Desktop,
        );
        let discovered = RuntimeInfo::new(
            42,
            18888,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Unknown,
        );

        let recovered = preserve_recorded_runtime_metadata(discovered, Some(&recorded));

        assert_eq!(recovered.pid, 42);
        assert_eq!(recovered.start_mode, RuntimeStartMode::Unknown);
        assert_eq!(recovered.host.as_deref(), Some("127.0.0.1"));
    }

    #[test]
    fn marker_cleanup_never_removes_another_runtime_owner() {
        let temp = tempfile::tempdir().expect("temporary marker directory");
        let pid_file = temp.path().join("bifrost.pid");
        let runtime_file = temp.path().join("runtime.json");
        let runtime = RuntimeInfo::new(
            222,
            18888,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );
        std::fs::write(&pid_file, "222").expect("write pid marker");
        std::fs::write(
            &runtime_file,
            serde_json::to_vec(&runtime).expect("serialize runtime marker"),
        )
        .expect("write runtime marker");

        assert!(!remove_runtime_markers_at(&pid_file, &runtime_file, 111)
            .expect("mismatched cleanup succeeds without mutation"));
        assert!(pid_file.exists());
        assert!(runtime_file.exists());

        assert!(remove_runtime_markers_at(&pid_file, &runtime_file, 222)
            .expect("matching cleanup succeeds"));
        assert!(!pid_file.exists());
        assert!(!runtime_file.exists());
    }

    #[test]
    fn marker_cleanup_removes_only_the_matching_marker_during_handoff() {
        let temp = tempfile::tempdir().expect("temporary marker directory");
        let pid_file = temp.path().join("bifrost.pid");
        let runtime_file = temp.path().join("runtime.json");
        let replacement = RuntimeInfo::new(
            222,
            18888,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );
        std::fs::write(&pid_file, "111").expect("write stale pid marker");
        std::fs::write(
            &runtime_file,
            serde_json::to_vec(&replacement).expect("serialize replacement runtime marker"),
        )
        .expect("write replacement runtime marker");

        assert!(remove_runtime_markers_at(&pid_file, &runtime_file, 111)
            .expect("stale owner cleanup succeeds"));
        assert!(!pid_file.exists());
        assert!(runtime_file.exists());
        assert_eq!(
            serde_json::from_slice::<RuntimeInfo>(
                &std::fs::read(&runtime_file).expect("read replacement runtime marker")
            )
            .expect("parse replacement runtime marker")
            .pid,
            222
        );
    }

    #[test]
    fn admin_runtime_overview_rejects_listener_pid_mismatch() {
        let current_pid = std::process::id();
        let overview = AdminRuntimeOverview {
            server: AdminRuntimeServer { port: 18888 },
            system: AdminRuntimeSystem {
                pid: current_pid,
                uptime_secs: 12,
                version: "0.0.test".to_string(),
                data_dir_fingerprint: Some("same-data-dir".to_string()),
            },
        };

        assert!(runtime_info_from_admin_overview(
            18888,
            overview,
            Some(current_pid.saturating_add(1)),
            Some("same-data-dir")
        )
        .is_none());
    }

    #[test]
    fn admin_runtime_overview_rejects_wrong_port_or_empty_version() {
        let current_pid = std::process::id();
        let wrong_port = AdminRuntimeOverview {
            server: AdminRuntimeServer { port: 18889 },
            system: AdminRuntimeSystem {
                pid: current_pid,
                uptime_secs: 12,
                version: "0.0.test".to_string(),
                data_dir_fingerprint: Some("same-data-dir".to_string()),
            },
        };
        assert!(
            runtime_info_from_admin_overview(18888, wrong_port, None, Some("same-data-dir"))
                .is_none()
        );

        let empty_version = AdminRuntimeOverview {
            server: AdminRuntimeServer { port: 18888 },
            system: AdminRuntimeSystem {
                pid: current_pid,
                uptime_secs: 12,
                version: " ".to_string(),
                data_dir_fingerprint: Some("same-data-dir".to_string()),
            },
        };
        assert!(runtime_info_from_admin_overview(
            18888,
            empty_version,
            None,
            Some("same-data-dir")
        )
        .is_none());

        let zero_pid = AdminRuntimeOverview {
            server: AdminRuntimeServer { port: 18888 },
            system: AdminRuntimeSystem {
                pid: 0,
                uptime_secs: 12,
                version: "0.0.test".to_string(),
                data_dir_fingerprint: Some("same-data-dir".to_string()),
            },
        };
        assert!(
            runtime_info_from_admin_overview(18888, zero_pid, None, Some("same-data-dir"))
                .is_none()
        );

        let foreign = AdminRuntimeOverview {
            server: AdminRuntimeServer { port: 18888 },
            system: AdminRuntimeSystem {
                pid: current_pid,
                uptime_secs: 12,
                version: "0.0.test".to_string(),
                data_dir_fingerprint: Some("foreign-data-dir".to_string()),
            },
        };
        assert!(
            runtime_info_from_admin_overview(18888, foreign, None, Some("same-data-dir")).is_none()
        );
    }

    #[test]
    fn discover_bifrost_runtime_reads_live_admin_overview() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let pid = std::process::id();
        let data_dir_fingerprint = bifrost_storage::data_dir_fingerprint();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept overview request");
            let mut request = [0_u8; 2048];
            let read = stream.read(&mut request).expect("read overview request");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET /_bifrost/api/system/overview "));

            let body = format!(
                r#"{{"server":{{"port":{port}}},"system":{{"pid":{pid},"uptime_secs":12,"version":"0.0.test","data_dir_fingerprint":"{data_dir_fingerprint}"}}}}"#
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("write overview response");
        });

        let runtime = discover_bifrost_runtime(port).expect("discover live overview");
        server.join().expect("overview server");

        assert_eq!(runtime.pid, pid);
        assert_eq!(runtime.port, port);
        assert_eq!(runtime.host.as_deref(), Some("127.0.0.1"));
    }

    #[test]
    fn recover_bifrost_runtime_repairs_missing_markers() {
        const MARKER: &str = "BIFROST_RUNTIME_RECOVERY_CHILD";
        if std::env::var_os(MARKER).is_none() {
            let temp = tempfile::tempdir().expect("temporary Bifrost data directory");
            let status = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .arg("--exact")
            .arg("process::tests::recover_bifrost_runtime_repairs_missing_markers")
            .arg("--nocapture")
            .env(MARKER, "1")
            .env("BIFROST_DATA_DIR", temp.path())
            .status()
            .expect("run isolated runtime recovery test");
            assert!(status.success());
            return;
        }

        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let pid = std::process::id();
        let data_dir_fingerprint = bifrost_storage::data_dir_fingerprint();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept recovery request");
            let mut request = [0_u8; 2048];
            let read = stream.read(&mut request).expect("read recovery request");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET /_bifrost/api/system/overview "));
            let body = format!(
                r#"{{"server":{{"port":{port}}},"system":{{"pid":{pid},"uptime_secs":1,"version":"0.0.test","data_dir_fingerprint":"{data_dir_fingerprint}"}}}}"#
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("write recovery response");
        });

        let recovered = recover_bifrost_runtime(port).expect("recover live runtime");
        server.join().expect("recovery server");

        assert_eq!(recovered.pid, pid);
        assert_eq!(read_pid(), Some(pid));
        assert_eq!(read_runtime_info().map(|runtime| runtime.port), Some(port));
    }

    #[test]
    fn test_find_process_on_port_returns_some_for_listening_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        // macOS can take a short moment to expose a newly bound listener to
        // lsof, especially while the full workspace suite is spawning many
        // child processes. Poll within a small bound instead of assuming the
        // first process-table snapshot is immediately consistent.
        let result = (0..20).find_map(|_| {
            let result = find_process_on_port(port);
            if result.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            result
        });
        assert!(
            result.is_some(),
            "should find the current process listening on port {}",
            port
        );

        let info = result.unwrap();
        assert_eq!(info.pid, std::process::id());
        assert!(!info.name.is_empty());

        drop(listener);
    }

    #[test]
    fn test_find_process_on_port_returns_none_for_free_port() {
        // Port zero asks the OS to allocate a real ephemeral port when binding;
        // it is never itself a listening port. Avoid releasing an ephemeral
        // port and racing another parallel test or process that can immediately
        // claim the same number before lsof/netstat runs.
        let result = find_process_on_port(0);
        assert!(
            result.is_none(),
            "should not find any process listening on reserved port zero"
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn wait_for_port_released_returns_quickly_when_port_is_free() {
        let mut attempts = Vec::new();
        for _ in 0..10 {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            drop(listener);

            let start = std::time::Instant::now();
            let freed = wait_for_port_released(port, std::time::Duration::from_secs(2));
            let elapsed = start.elapsed();
            attempts.push((port, freed, elapsed));
            if freed {
                assert!(
                    elapsed < std::time::Duration::from_millis(1500),
                    "free port should return well before the 2s timeout; took {:?}",
                    elapsed
                );
                return;
            }
        }
        panic!("expected one free ephemeral port to be reported free; attempts={attempts:?}");
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn wait_for_port_released_times_out_when_port_is_held() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let start = std::time::Instant::now();
        let freed = wait_for_port_released(port, std::time::Duration::from_millis(400));
        let elapsed = start.elapsed();
        drop(listener);

        assert!(!freed, "held port {} should NOT be reported free", port);
        assert!(
            elapsed >= std::time::Duration::from_millis(350),
            "probe should use most of the budget; took {:?}",
            elapsed
        );
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn wait_for_port_released_times_out_when_udp_port_is_held() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();

        let start = std::time::Instant::now();
        let freed = wait_for_port_released(port, std::time::Duration::from_millis(400));
        let elapsed = start.elapsed();
        drop(socket);

        assert!(!freed, "held UDP port {} should NOT be reported free", port);
        assert!(
            elapsed >= std::time::Duration::from_millis(350),
            "probe should use most of the budget; took {:?}",
            elapsed
        );
    }

    #[test]
    fn runtime_info_defaults_old_json_to_not_restartable() {
        let json = r#"{
          "pid": 42,
          "port": 9900,
          "host": "127.0.0.1"
        }"#;

        let info: RuntimeInfo = serde_json::from_str(json).expect("old runtime json parses");

        assert_eq!(info.start_mode, RuntimeStartMode::Unknown);
        assert!(!info.restartable_runtime);
        assert!(!info.restartable_daemon());
    }

    #[test]
    fn runtime_info_accepts_legacy_start_mode_alias() {
        let json = r#"{
          "pid": 42,
          "port": 9900,
          "start_mode": "daemon",
          "restartable_runtime": true,
          "binary_path": "/tmp/bifrost"
        }"#;

        let info: RuntimeInfo = serde_json::from_str(json).expect("legacy runtime json parses");

        assert_eq!(info.start_mode, RuntimeStartMode::Daemon);
        assert!(info.restartable_daemon());
        assert_eq!(info.binary_path, Some(PathBuf::from("/tmp/bifrost")));
    }

    #[test]
    fn runtime_info_new_daemon_is_restartable() {
        let info = RuntimeInfo::new(
            42,
            9900,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );

        assert!(info.restartable_runtime);
        assert!(info.restartable_daemon());
        assert_eq!(info.start_mode, RuntimeStartMode::Daemon);

        let json = serde_json::to_value(&info).expect("runtime info serializes");
        assert_eq!(json["runtime_start_mode"], "daemon");
        assert!(json.get("start_mode").is_none());
    }

    #[test]
    fn runtime_info_new_desktop_is_app_bound_not_cli_restartable() {
        let info = RuntimeInfo::new(
            42,
            9900,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Desktop,
        );

        assert!(!info.restartable_runtime);
        assert!(!info.restartable_daemon());
        assert_eq!(info.start_mode, RuntimeStartMode::Desktop);

        let json = serde_json::to_value(&info).expect("runtime info serializes");
        assert_eq!(json["runtime_start_mode"], "desktop");
    }
}
