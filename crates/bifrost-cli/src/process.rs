pub mod launch_env;
pub(crate) mod owner;
mod proxy_intent;
#[cfg(all(unix, not(target_os = "macos")))]
pub use launch_env::apply_preserved_runtime_env_to_current_process;
#[cfg(test)]
pub use launch_env::ServiceManagerKind;
pub use launch_env::{
    append_runtime_launch_extra_args_os, apply_preserved_runtime_env,
    collect_current_env_configured_listener_keys, collect_current_preserved_runtime_env,
    detect_current_service_manager, load_preserved_runtime_env_for_restart,
    plan_supervised_upgrade_restart, resolve_pid_service_manager, resolve_runtime_service_manager,
    restart_systemd_service, runtime_launch_extra_args, write_runtime_env_snapshot,
    RuntimeLaunchMetadata, RuntimeServiceManager, SupervisedUpgradeRestartPlan,
};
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
    #[serde(flatten, default)]
    pub launch: RuntimeLaunchMetadata,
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
            launch: RuntimeLaunchMetadata::default(),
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
    pub fn with_launch_metadata(mut self, launch: RuntimeLaunchMetadata) -> Self {
        self.launch = launch;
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
        launch: RuntimeLaunchMetadata::default(),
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
    discovered.launch = recorded.launch.clone();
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
    probe_runtime_version(port, None)
}

fn probe_runtime_version(
    port: u16,
    version: Option<&str>,
) -> Option<(RuntimeInfo, Option<String>)> {
    let url = format!("http://127.0.0.1:{port}/_bifrost/api/system/overview");
    let response = bifrost_core::direct_ureq_agent_builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .get(&url)
        .call()
        .ok()?;
    let overview = response.into_json::<AdminRuntimeOverview>().ok()?;
    if version.is_some_and(|expected| {
        overview.system.version.trim_start_matches('v') != expected.trim_start_matches('v')
    }) {
        return None;
    }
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
    discover_runtime_version(port, None)
}

pub(crate) fn discover_runtime_version(port: u16, version: Option<&str>) -> Option<RuntimeInfo> {
    let expected = bifrost_storage::data_dir_fingerprint();
    let (runtime, observed) = probe_runtime_version(port, version)?;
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
    if let Some(data_dir) = runtime_file.parent() {
        let env_file = launch_env::runtime_env_file_for(data_dir);
        let _ = launch_env::remove_runtime_env_snapshot_at(&env_file, expected_pid);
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
mod tests;
