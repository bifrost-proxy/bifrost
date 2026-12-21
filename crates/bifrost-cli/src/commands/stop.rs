use bifrost_storage::set_data_dir;

use crate::config::get_bifrost_dir;
use crate::process::{is_process_running, read_pid, read_runtime_info, remove_pid};

pub(crate) const STOP_INVOKED_BY_TRAY_ENV: &str = "BIFROST_TRAY_INVOKED_STOP";
pub(crate) const DESKTOP_AUTHORIZED_STOP_ENV: &str = "BIFROST_DESKTOP_AUTHORIZED_STOP_INTERNAL";
pub(crate) const DESKTOP_RESTART_STOP_ENV: &str = "BIFROST_DESKTOP_RESTART_STOP_INTERNAL";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopSystemProxyMode {
    ForegroundCleanupBeforeStop,
    PreserveForRestart,
}

impl StopSystemProxyMode {
    fn shutdown_mode(self) -> bifrost_core::SystemProxyShutdownMode {
        match self {
            Self::ForegroundCleanupBeforeStop => {
                bifrost_core::SystemProxyShutdownMode::ForegroundCleanup
            }
            Self::PreserveForRestart => bifrost_core::SystemProxyShutdownMode::PreserveForRestart,
        }
    }

    fn should_cleanup_in_stop_process(self) -> bool {
        matches!(self, Self::ForegroundCleanupBeforeStop)
    }

    fn marker_write_must_succeed(self) -> bool {
        matches!(self, Self::PreserveForRestart)
    }
}

fn host_matches_system_proxy(proxy_host: &str, runtime_host: &str) -> bool {
    let proxy_host = proxy_host
        .trim()
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();
    let runtime_host = runtime_host
        .trim()
        .trim_matches(['[', ']'])
        .to_ascii_lowercase();

    if proxy_host == runtime_host {
        return true;
    }

    matches!(
        (proxy_host.as_str(), runtime_host.as_str()),
        ("localhost", "127.0.0.1")
            | ("127.0.0.1", "localhost")
            | ("::1", "127.0.0.1")
            | ("127.0.0.1", "::1")
            | ("::1", "localhost")
            | ("localhost", "::1")
    )
}

fn runtime_system_proxy_host(runtime_host: Option<&str>) -> &str {
    match runtime_host {
        Some("0.0.0.0") | Some("[::]") | Some("::") | None | Some("") => "127.0.0.1",
        Some(host) => host,
    }
}

fn handle_system_proxy_recover_result<F>(
    result: bifrost_core::Result<()>,
    read_ownership: F,
) -> bool
where
    F: FnOnce() -> bifrost_core::Result<Option<bifrost_core::ManagedSystemProxyOwnership>>,
{
    match result {
        Ok(()) => true,
        Err(error)
            if error.is_incomplete_system_proxy_restore()
                && matches!(read_ownership(), Ok(None)) =>
        {
            eprintln!(
                "Warning: System proxy routing disabled with incomplete dormant endpoint restoration: {error}"
            );
            let message = "system proxy routing disabled and active lease retired with incomplete dormant endpoint restoration";
            tracing::warn!(target: "bifrost_cli::stop", error = %error, "{message}");
            true
        }
        Err(error) => {
            eprintln!("Failed to recover system proxy: {error}");
            false
        }
    }
}

fn is_proxy_active_for_runtime(
    current: &bifrost_core::ProxyBackup,
    runtime_info: Option<&crate::process::RuntimeInfo>,
) -> bool {
    current.enable
        && runtime_info.is_some_and(|info| {
            current.port == info.port
                && host_matches_system_proxy(
                    &current.host,
                    runtime_system_proxy_host(info.host.as_deref()),
                )
        })
}

fn handle_system_proxy_disable_outcome<F, G>(
    result: bifrost_core::Result<bifrost_core::SystemProxyDisableOutcome>,
    read_ownership: F,
    is_bifrost_proxy_still_active: G,
) -> bool
where
    F: FnOnce() -> bifrost_core::Result<Option<bifrost_core::ManagedSystemProxyOwnership>>,
    G: FnOnce() -> bool,
{
    match result {
        Ok(bifrost_core::SystemProxyDisableOutcome::Disabled) => {
            println!("System proxy disabled.");
            true
        }
        Ok(bifrost_core::SystemProxyDisableOutcome::NotEnabled) => true,
        Ok(bifrost_core::SystemProxyDisableOutcome::OwnedByOther) => {
            eprintln!("System proxy points to another proxy; leaving it unchanged.");
            false
        }
        Err(error)
            if error.is_incomplete_system_proxy_restore()
                && matches!(read_ownership(), Ok(None))
                && !is_bifrost_proxy_still_active() =>
        {
            eprintln!(
                "Warning: System proxy routing disabled with incomplete dormant endpoint restoration: {error}"
            );
            let message = "system proxy disabled with incomplete dormant endpoint restoration";
            tracing::warn!(target: "bifrost_cli::stop", error = %error, "{message}");
            true
        }
        Err(error) => {
            eprintln!("Failed to disable system proxy: {error}");
            false
        }
    }
}

fn read_managed_system_proxy_ownership(
    bifrost_dir: &std::path::Path,
) -> bifrost_core::Result<Option<bifrost_core::ManagedSystemProxyOwnership>> {
    bifrost_core::SystemProxyManager::new(bifrost_dir.to_path_buf()).read_managed_ownership()
}

fn recover_system_proxy_for_stop(bifrost_dir: &std::path::Path) -> bool {
    handle_system_proxy_recover_result(
        bifrost_core::SystemProxyManager::recover_from_crash(bifrost_dir),
        || read_managed_system_proxy_ownership(bifrost_dir),
    )
}

fn cleanup_proxy_state(bifrost_dir: &std::path::Path) -> bool {
    let mut success = recover_system_proxy_for_stop(bifrost_dir);

    success &= ensure_system_proxy_disabled(bifrost_dir);

    if let Err(e) = bifrost_core::ShellProxyManager::recover_from_crash(bifrost_dir) {
        eprintln!("Failed to recover CLI proxy: {}", e);
        success = false;
    }
    let mut shell_manager = bifrost_core::ShellProxyManager::new(bifrost_dir.to_path_buf());
    let _ = shell_manager.disable_persistent();
    if let Err(e) = bifrost_core::CliProxyEnvironmentManager::disable_all_managed() {
        eprintln!("Failed to disable standalone CLI proxy environment: {}", e);
        success = false;
    }
    success
}

fn write_shutdown_marker_for_stop(
    bifrost_dir: &std::path::Path,
    mode: StopSystemProxyMode,
) -> bifrost_core::Result<()> {
    let marker_result =
        bifrost_core::write_system_proxy_shutdown_mode(bifrost_dir, mode.shutdown_mode());
    if marker_result.is_ok() || mode.marker_write_must_succeed() {
        return marker_result;
    }

    if let Err(error) = marker_result {
        eprintln!(
            "Warning: failed to write system proxy shutdown marker; continuing stop after foreground cleanup: {error}"
        );
        tracing::warn!(
            target: "bifrost_cli::stop",
            error = %error,
            "failed to write best-effort foreground cleanup marker"
        );
    }
    Ok(())
}

fn ensure_system_proxy_disabled(bifrost_dir: &std::path::Path) -> bool {
    let supported = bifrost_core::SystemProxyManager::is_supported();
    let runtime_info = supported.then(read_runtime_info).flatten();
    ensure_system_proxy_disabled_with(
        supported,
        runtime_info.as_ref(),
        bifrost_core::SystemProxyManager::get_current,
        |host, port| {
            bifrost_core::SystemProxyManager::new(bifrost_dir.to_path_buf())
                .disable_if_matches(host, port)
        },
        || read_managed_system_proxy_ownership(bifrost_dir),
    )
}

fn ensure_system_proxy_disabled_with<C, D, O>(
    supported: bool,
    runtime_info: Option<&crate::process::RuntimeInfo>,
    mut get_current: C,
    disable_if_matches: D,
    read_ownership: O,
) -> bool
where
    C: FnMut() -> bifrost_core::Result<bifrost_core::ProxyBackup>,
    D: FnOnce(&str, u16) -> bifrost_core::Result<bifrost_core::SystemProxyDisableOutcome>,
    O: FnOnce() -> bifrost_core::Result<Option<bifrost_core::ManagedSystemProxyOwnership>>,
{
    if !supported {
        return true;
    }

    let current = match get_current() {
        Ok(c) => c,
        Err(error) => {
            eprintln!("Failed to inspect current system proxy: {error}");
            return false;
        }
    };

    if !is_proxy_active_for_runtime(&current, runtime_info) {
        return true;
    }

    let outcome = disable_if_matches(&current.host, current.port);
    handle_system_proxy_disable_outcome(outcome, read_ownership, || {
        get_current()
            .map(|latest| is_proxy_active_for_runtime(&latest, runtime_info))
            .unwrap_or(true)
    })
}

fn should_stop_tray_helper() -> bool {
    std::env::var(STOP_INVOKED_BY_TRAY_ENV).as_deref() != Ok("1")
}

fn cleanup_tray_helper_after_cli_stop(bifrost_dir: &std::path::Path) {
    if should_stop_tray_helper() {
        crate::commands::tray_launcher::stop_tray_helper(bifrost_dir);
    }
}

fn should_clear_cli_upgrade_handoff_on_stop(
    system_proxy_mode: StopSystemProxyMode,
    desktop_authorized: bool,
) -> bool {
    matches!(
        system_proxy_mode,
        StopSystemProxyMode::ForegroundCleanupBeforeStop
    ) && !desktop_authorized
}

fn clear_cli_owned_upgrade_relaunch_marker(bifrost_dir: &std::path::Path) -> bool {
    let marker_path = bifrost_dir.join("desktop-upgrade-relaunch.json");
    let Ok(content) = std::fs::read_to_string(&marker_path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
        return false;
    };
    let is_cli_owned = value
        .get("old_core_pid")
        .is_none_or(serde_json::Value::is_null);
    if !is_cli_owned {
        return false;
    }
    std::fs::remove_file(&marker_path).is_ok()
}

fn finish_cli_stop_cleanup(
    bifrost_dir: &std::path::Path,
    system_proxy_mode: StopSystemProxyMode,
    pid: u32,
) -> bifrost_core::Result<()> {
    cleanup_tray_helper_after_cli_stop(bifrost_dir);
    remove_pid(pid)?;
    let desktop_authorized = std::env::var(DESKTOP_AUTHORIZED_STOP_ENV).as_deref() == Ok("1");
    if should_clear_cli_upgrade_handoff_on_stop(system_proxy_mode, desktop_authorized) {
        clear_cli_owned_upgrade_relaunch_marker(bifrost_dir);
    }
    Ok(())
}

pub(super) fn reject_live_desktop_owned_runtime() -> bifrost_core::Result<()> {
    let Some(runtime) = read_runtime_info() else {
        return Ok(());
    };
    let desktop_authorized = std::env::var(DESKTOP_AUTHORIZED_STOP_ENV).as_deref() == Ok("1");
    if !should_reject_desktop_owned_runtime(
        &runtime,
        is_process_running(runtime.pid),
        bifrost_core::get_process_start_time_ms(runtime.pid),
        desktop_authorized,
    ) {
        return Ok(());
    }

    Err(bifrost_core::BifrostError::Config(format!(
        "Bifrost Service is owned by the Desktop app (PID: {}, port {}). Quit Bifrost Desktop to stop it; the CLI will not terminate an app-bound Service.",
        runtime.pid, runtime.port
    )))
}

fn should_reject_desktop_owned_runtime(
    runtime: &crate::process::RuntimeInfo,
    process_running: bool,
    observed_started_at_ms: Option<u64>,
    desktop_authorized: bool,
) -> bool {
    !desktop_authorized
        && crate::process::runtime_is_live_desktop_owned(
            runtime,
            process_running,
            observed_started_at_ms,
        )
}

pub fn run_stop_on_port(recovery_port: u16) -> bifrost_core::Result<()> {
    let desktop_restart_stop = std::env::var(DESKTOP_RESTART_STOP_ENV).ok();
    let desktop_authorized_stop = std::env::var(DESKTOP_AUTHORIZED_STOP_ENV).ok();
    run_stop_with_system_proxy_mode(
        stop_system_proxy_mode_for_desktop_request(
            desktop_restart_stop.as_deref(),
            desktop_authorized_stop.as_deref(),
        ),
        recovery_port,
    )
}

pub fn run_stop_for_restart() -> bifrost_core::Result<()> {
    run_stop_for_restart_on_port(9900)
}

pub fn run_stop_for_restart_on_port(recovery_port: u16) -> bifrost_core::Result<()> {
    run_stop_with_system_proxy_mode(StopSystemProxyMode::PreserveForRestart, recovery_port)
}

fn stop_system_proxy_mode_for_desktop_request(
    restart_value: Option<&str>,
    authorized_value: Option<&str>,
) -> StopSystemProxyMode {
    if restart_value == Some("1") && authorized_value == Some("1") {
        StopSystemProxyMode::PreserveForRestart
    } else {
        StopSystemProxyMode::ForegroundCleanupBeforeStop
    }
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
enum StopSignalOutcome {
    Sent,
    AlreadyExited,
}

#[cfg(unix)]
fn send_stop_signal(
    pid: u32,
    signal: impl FnOnce(u32) -> std::result::Result<(), nix::errno::Errno>,
) -> bifrost_core::Result<StopSignalOutcome> {
    match signal(pid) {
        Ok(()) => Ok(StopSignalOutcome::Sent),
        // Automatic recovery daemons also observe the shutdown marker. They
        // can exit during foreground proxy cleanup, after our liveness check
        // but before SIGTERM. Only ESRCH proves that no signal is needed.
        Err(nix::errno::Errno::ESRCH) => Ok(StopSignalOutcome::AlreadyExited),
        Err(error) => Err(bifrost_core::BifrostError::Config(format!(
            "Failed to send SIGTERM: {}",
            error
        ))),
    }
}

fn run_stop_with_system_proxy_mode(
    system_proxy_mode: StopSystemProxyMode,
    recovery_port: u16,
) -> bifrost_core::Result<()> {
    stop_with_admission(system_proxy_mode, recovery_port, None)
}

type RestartAdmission<'a> = dyn Fn(&std::path::Path, u32) -> bifrost_core::Result<()> + 'a;

#[cfg(target_os = "macos")]
pub(super) fn stop_for_scheduled_restart(
    port: u16,
    admit: &RestartAdmission<'_>,
) -> bifrost_core::Result<()> {
    stop_with_admission(StopSystemProxyMode::PreserveForRestart, port, Some(admit))
}

fn stop_with_admission(
    system_proxy_mode: StopSystemProxyMode,
    recovery_port: u16,
    admit: Option<&RestartAdmission<'_>>,
) -> bifrost_core::Result<()> {
    let bifrost_dir = get_bifrost_dir()?;
    set_data_dir(bifrost_dir.clone());
    let recovered_runtime = crate::process::resolve_bifrost_runtime(recovery_port, admit.is_none());
    reject_live_desktop_owned_runtime()?;

    let pid = if let Some(runtime) = recovered_runtime {
        runtime.pid
    } else if let Some(recorded_pid) = read_pid() {
        if is_process_running(recorded_pid) {
            return Err(bifrost_core::BifrostError::Config(format!(
                "PID {} is still running, but Bifrost could not verify that it belongs to the active data directory. Refusing to stop it.",
                recorded_pid
            )));
        }
        recorded_pid
    } else {
        return Err(bifrost_core::BifrostError::NotFound(
            "No PID file found. Is the proxy running?".to_string(),
        ));
    };

    // A confirmed crash still needs an explicit restart handoff marker. Without
    // it, the replacement process can interpret the abrupt exit as a terminal
    // shutdown and restore the system proxy before immediately applying it
    // again.
    if let Some(stop_reserved) = admit {
        // A scheduled restart keeps the old daemon's runtime markers for
        // guarded republish. Do not perform generic PID-only cleanup.
        return stop_reserved(&bifrost_dir, pid);
    } else if system_proxy_mode.marker_write_must_succeed() {
        write_shutdown_marker_for_stop(&bifrost_dir, system_proxy_mode)?;
    }

    if !is_process_running(pid) {
        if system_proxy_mode.should_cleanup_in_stop_process() {
            let _ = cleanup_proxy_state(&bifrost_dir);
        }
        finish_cli_stop_cleanup(&bifrost_dir, system_proxy_mode, pid)?;
        println!("Bifrost proxy is not running (stale PID file removed).");
        return Ok(());
    }

    if !system_proxy_mode.marker_write_must_succeed() {
        write_shutdown_marker_for_stop(&bifrost_dir, system_proxy_mode)?;
    }

    if system_proxy_mode.should_cleanup_in_stop_process() {
        println!("Cleaning managed proxy settings before stopping Bifrost proxy...");
        if !cleanup_proxy_state(&bifrost_dir) {
            let _ = bifrost_core::consume_system_proxy_shutdown_mode(&bifrost_dir);
            return Err(bifrost_core::BifrostError::Config(
                "Managed proxy cleanup failed before stopping Bifrost; service is still running to avoid breaking network connectivity.".to_string(),
            ));
        }
    }

    #[cfg(unix)]
    {
        use nix::sys::signal::{kill, Signal};
        use nix::unistd::Pid;

        println!("Stopping Bifrost proxy (PID: {})...", pid);
        if send_stop_signal(pid, |pid| kill(Pid::from_raw(pid as i32), Signal::SIGTERM))?
            == StopSignalOutcome::AlreadyExited
        {
            finish_cli_stop_cleanup(&bifrost_dir, system_proxy_mode, pid)?;
            println!("Bifrost proxy stopped.");
            return Ok(());
        }

        // Poll for the process to exit. The graceful shutdown usually completes
        // within tens of milliseconds, so probe with a fine 5ms granularity for
        // the first ~200ms to make the command "notice" the exit promptly, then
        // degrade to a coarse 100ms interval to keep the overall ~30s budget
        // (with SIGKILL escalation near the 25s mark) without busy-spinning.
        const FAST_PROBE_INTERVAL_MS: u64 = 5;
        const FAST_PROBE_COUNT: u64 = 40; // 40 * 5ms = first ~200ms covered finely
        const SLOW_PROBE_INTERVAL_MS: u64 = 100;
        const SIGKILL_DEADLINE_MS: u64 = 25_000;
        const TOTAL_BUDGET_MS: u64 = 30_000;

        let mut elapsed_ms: u64 = 0;
        let mut sigkill_sent = false;
        while elapsed_ms < TOTAL_BUDGET_MS {
            let interval_ms = if elapsed_ms < FAST_PROBE_COUNT * FAST_PROBE_INTERVAL_MS {
                FAST_PROBE_INTERVAL_MS
            } else {
                SLOW_PROBE_INTERVAL_MS
            };
            std::thread::sleep(std::time::Duration::from_millis(interval_ms));
            elapsed_ms += interval_ms;

            if !is_process_running(pid) {
                finish_cli_stop_cleanup(&bifrost_dir, system_proxy_mode, pid)?;
                println!("Bifrost proxy stopped.");
                return Ok(());
            }

            if !sigkill_sent && elapsed_ms >= SIGKILL_DEADLINE_MS {
                println!("Sending SIGKILL...");
                let _ = kill(Pid::from_raw(pid as i32), Signal::SIGKILL);
                sigkill_sent = true;
            }
        }

        finish_cli_stop_cleanup(&bifrost_dir, system_proxy_mode, pid)?;
        println!("Bifrost proxy stopped (forced).");
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE,
        };

        println!("Stopping Bifrost proxy (PID: {})...", pid);

        let handle = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };

        if handle.is_null() {
            eprintln!(
                "Failed to open process (PID: {}). It may have already exited.",
                pid
            );
            finish_cli_stop_cleanup(&bifrost_dir, system_proxy_mode, pid)?;
        } else {
            let terminated = unsafe { TerminateProcess(handle, 1) };
            if terminated != 0 {
                unsafe {
                    WaitForSingleObject(handle, 5000);
                }
                finish_cli_stop_cleanup(&bifrost_dir, system_proxy_mode, pid)?;
                println!("Bifrost proxy stopped.");
            } else {
                eprintln!("Failed to terminate process (PID: {}).", pid);
            }
            unsafe {
                CloseHandle(handle);
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        println!("Stop command is not supported on this platform.");
        println!("Please terminate the process manually (PID: {}).", pid);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{
        runtime_is_live_desktop_owned, write_runtime_info, RuntimeInfo, RuntimeStartMode,
    };

    #[cfg(unix)]
    #[test]
    fn stop_accepts_exit_between_foreground_cleanup_and_sigterm() {
        let verified_pid = 42;
        let outcome = send_stop_signal(verified_pid, |pid| {
            assert_eq!(pid, verified_pid);
            // The marker watcher has already exited the verified daemon.
            Err(nix::errno::Errno::ESRCH)
        })
        .expect("an already-exited daemon is a successful stop");
        assert_eq!(outcome, StopSignalOutcome::AlreadyExited);
    }

    #[cfg(unix)]
    #[test]
    fn stop_waits_for_exit_after_a_successful_sigterm() {
        assert_eq!(
            send_stop_signal(42, |_| Ok(())).unwrap(),
            StopSignalOutcome::Sent
        );
    }

    #[cfg(unix)]
    #[test]
    fn stop_preserves_signal_errors_other_than_a_missing_process() {
        for errno in [nix::errno::Errno::EPERM, nix::errno::Errno::EINVAL] {
            let error = send_stop_signal(42, |_| Err(errno))
                .expect_err("signal failure must not claim that the daemon exited");
            assert!(error.to_string().contains("Failed to send SIGTERM"));
            assert!(error.to_string().contains(&errno.to_string()));
        }
    }

    #[test]
    fn host_matching_accepts_loopback_aliases() {
        assert!(host_matches_system_proxy("localhost", "127.0.0.1"));
        assert!(host_matches_system_proxy("[::1]", "localhost"));
    }

    #[test]
    fn runtime_system_proxy_host_maps_wildcard_to_loopback() {
        assert_eq!(runtime_system_proxy_host(Some("0.0.0.0")), "127.0.0.1");
        assert_eq!(runtime_system_proxy_host(Some("::")), "127.0.0.1");
        assert_eq!(
            runtime_system_proxy_host(Some("192.168.1.2")),
            "192.168.1.2"
        );
    }

    #[test]
    fn desktop_restart_stop_selects_preserve_for_restart_mode() {
        assert_eq!(
            stop_system_proxy_mode_for_desktop_request(Some("1"), Some("1")),
            StopSystemProxyMode::PreserveForRestart
        );
        assert_eq!(
            stop_system_proxy_mode_for_desktop_request(Some("1"), None),
            StopSystemProxyMode::ForegroundCleanupBeforeStop
        );
        assert_eq!(
            stop_system_proxy_mode_for_desktop_request(None, Some("1")),
            StopSystemProxyMode::ForegroundCleanupBeforeStop
        );
        assert!(StopSystemProxyMode::PreserveForRestart.marker_write_must_succeed());
        assert!(!StopSystemProxyMode::ForegroundCleanupBeforeStop.marker_write_must_succeed());
    }

    #[test]
    fn desktop_runtime_ownership_requires_a_live_matching_process_identity() {
        let desktop = RuntimeInfo::new(
            std::process::id(),
            9900,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Desktop,
        );
        let daemon = RuntimeInfo::new(
            std::process::id(),
            9900,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );

        let desktop_started_at = desktop.started_at_ms;
        assert!(runtime_is_live_desktop_owned(
            &desktop,
            true,
            desktop_started_at
        ));
        assert!(!runtime_is_live_desktop_owned(
            &desktop,
            false,
            desktop_started_at
        ));
        assert!(!runtime_is_live_desktop_owned(
            &daemon,
            true,
            daemon.started_at_ms
        ));
        assert!(!runtime_is_live_desktop_owned(
            &desktop,
            true,
            desktop_started_at.map(|started_at| started_at.saturating_add(10_000)),
        ));
        assert!(should_reject_desktop_owned_runtime(
            &desktop,
            true,
            desktop_started_at,
            false,
        ));
        assert!(!should_reject_desktop_owned_runtime(
            &desktop,
            true,
            desktop_started_at,
            true,
        ));
        assert!(!should_reject_desktop_owned_runtime(
            &desktop,
            false,
            desktop_started_at,
            false,
        ));
        assert!(!should_reject_desktop_owned_runtime(
            &daemon,
            true,
            daemon.started_at_ms,
            false,
        ));
        assert!(should_reject_desktop_owned_runtime(
            &RuntimeInfo {
                started_at_ms: None,
                ..desktop
            },
            true,
            desktop_started_at,
            false,
        ));
    }

    #[test]
    fn live_desktop_runtime_rejects_user_stop_and_restart_but_allows_internal_stop() {
        let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
        const CHILD_ENV: &str = "BIFROST_TEST_DESKTOP_OWNERSHIP_STOP_CHILD";
        const TEST_NAME: &str = "commands::stop::tests::live_desktop_runtime_rejects_user_stop_and_restart_but_allows_internal_stop";
        if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
            let temp = tempfile::tempdir().expect("tempdir");
            let status = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env("BIFROST_DATA_DIR", temp.path())
            .env_remove(DESKTOP_AUTHORIZED_STOP_ENV)
            .status()
            .expect("spawn isolated ownership stop test");
            assert!(status.success(), "isolated ownership stop test failed");
            return;
        }

        assert!(reject_live_desktop_owned_runtime().is_ok());
        assert!(ensure_system_proxy_disabled(
            &get_bifrost_dir().expect("isolated bifrost dir")
        ));

        let runtime = RuntimeInfo::new(
            std::process::id(),
            9900,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Desktop,
        );
        write_runtime_info(&runtime).expect("write desktop runtime");

        let stop_error =
            reject_live_desktop_owned_runtime().expect_err("user stop must be rejected");
        assert!(stop_error.to_string().contains("owned by the Desktop app"));

        let restart_error = crate::commands::run_restart(crate::commands::RestartOptions {
            force: true,
            ..Default::default()
        })
        .expect_err("force restart must not take over a Desktop runtime");
        assert!(restart_error
            .to_string()
            .contains("owned by the Desktop app"));

        std::env::set_var(DESKTOP_AUTHORIZED_STOP_ENV, "1");
        assert!(reject_live_desktop_owned_runtime().is_ok());
    }

    fn sample_managed_ownership() -> bifrost_core::ManagedSystemProxyOwnership {
        bifrost_core::ManagedSystemProxyOwnership {
            schema_version: 3,
            generation: "active-generation".to_string(),
            original: bifrost_core::ProxyBackup {
                enable: false,
                host: String::new(),
                port: 0,
                bypass: String::new(),
            },
            target: bifrost_core::ProxyBackup {
                enable: true,
                host: "127.0.0.1".to_string(),
                port: 9900,
                bypass: "localhost".to_string(),
            },
            applied: true,
            phase: Some(bifrost_core::system_proxy::ManagedSystemProxyPhase::Applied),
            authorization_suppressed: false,
        }
    }

    #[test]
    fn recover_result_accepts_incomplete_restore_only_after_ownership_is_retired() {
        assert!(handle_system_proxy_recover_result(Ok(()), || {
            panic!("ownership should not be read when recovery succeeds")
        }));

        let incomplete = || {
            Err(bifrost_core::BifrostError::Config(
                "IncompleteRestore: owned empty/zero dormant proxy fields are disabled".into(),
            ))
        };
        let capture = WarnLogCapture::default();
        tracing::subscriber::with_default(capture.clone(), || {
            assert!(handle_system_proxy_recover_result(incomplete(), || Ok(
                None
            )));
        });
        assert!(!handle_system_proxy_recover_result(incomplete(), || Ok(
            Some(sample_managed_ownership())
        )));
        assert!(!handle_system_proxy_recover_result(incomplete(), || Err(
            bifrost_core::BifrostError::Config("cannot read ownership".into())
        )));
        assert!(!handle_system_proxy_recover_result(
            Err(bifrost_core::BifrostError::Config(
                "RequiresAdmin: permission denied".into()
            )),
            || Ok(None),
        ));

        let warnings = capture.0.lock().expect("warn log capture mutex");
        assert!(warnings.iter().any(|entry| {
            entry.contains("IncompleteRestore:")
                && entry
                    .contains("active lease retired with incomplete dormant endpoint restoration")
        }));
    }

    #[test]
    fn disable_outcome_accepts_incomplete_restore_only_when_retired_and_inactive() {
        assert!(handle_system_proxy_disable_outcome(
            Ok(bifrost_core::SystemProxyDisableOutcome::Disabled),
            || panic!("ownership should not be read on Disabled"),
            || panic!("live proxy should not be rechecked on Disabled"),
        ));
        assert!(handle_system_proxy_disable_outcome(
            Ok(bifrost_core::SystemProxyDisableOutcome::NotEnabled),
            || panic!("ownership should not be read on NotEnabled"),
            || panic!("live proxy should not be rechecked on NotEnabled"),
        ));
        assert!(!handle_system_proxy_disable_outcome(
            Ok(bifrost_core::SystemProxyDisableOutcome::OwnedByOther),
            || Ok(None),
            || false,
        ));

        let incomplete = || {
            Err(bifrost_core::BifrostError::Config(
                "IncompleteRestore: owned empty/zero dormant proxy fields are disabled".into(),
            ))
        };
        let capture = WarnLogCapture::default();
        tracing::subscriber::with_default(capture.clone(), || {
            assert!(handle_system_proxy_disable_outcome(
                incomplete(),
                || Ok(None),
                || false,
            ));
        });
        assert!(!handle_system_proxy_disable_outcome(
            incomplete(),
            || Ok(None),
            || true,
        ));
        assert!(!handle_system_proxy_disable_outcome(
            incomplete(),
            || Ok(Some(sample_managed_ownership())),
            || false,
        ));
        assert!(!handle_system_proxy_disable_outcome(
            Err(bifrost_core::BifrostError::Config(
                "RequiresAdmin: permission denied".into()
            )),
            || Ok(None),
            || false,
        ));

        let warnings = capture.0.lock().expect("warn log capture mutex");
        assert!(warnings.iter().any(|entry| {
            entry.contains("IncompleteRestore:")
                && entry
                    .contains("system proxy disabled with incomplete dormant endpoint restoration")
        }));
    }

    #[derive(Clone, Default)]
    struct WarnLogCapture(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    #[derive(Default)]
    struct WarnFieldCollector(Vec<String>);

    impl tracing::field::Visit for WarnFieldCollector {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push(format!("{}={:?}", field.name(), value));
        }
    }

    impl tracing::Subscriber for WarnLogCapture {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() == tracing::Level::WARN
        }

        fn new_span(&self, _attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut collector = WarnFieldCollector::default();
            event.record(&mut collector);
            self.0
                .lock()
                .expect("warn log capture mutex")
                .push(collector.0.join(" "));
        }
    }

    #[test]
    fn is_proxy_active_for_runtime_matches_only_enabled_bifrost_target() {
        let runtime = RuntimeInfo::new(
            std::process::id(),
            9900,
            None,
            Some("0.0.0.0".to_string()),
            RuntimeStartMode::Desktop,
        );
        let enabled_match = bifrost_core::ProxyBackup {
            enable: true,
            host: "127.0.0.1".to_string(),
            port: 9900,
            bypass: String::new(),
        };
        let disabled_dormant = bifrost_core::ProxyBackup {
            enable: false,
            ..enabled_match.clone()
        };
        let other_port = bifrost_core::ProxyBackup {
            port: 8080,
            ..enabled_match.clone()
        };
        assert!(is_proxy_active_for_runtime(&enabled_match, Some(&runtime)));
        assert!(!is_proxy_active_for_runtime(
            &disabled_dormant,
            Some(&runtime)
        ));
        assert!(!is_proxy_active_for_runtime(&other_port, Some(&runtime)));
        assert!(!is_proxy_active_for_runtime(&enabled_match, None));
    }

    #[test]
    fn ensure_system_proxy_disabled_with_rechecks_live_proxy_after_incomplete_restore() {
        let runtime = RuntimeInfo::new(
            std::process::id(),
            9900,
            None,
            Some("0.0.0.0".to_string()),
            RuntimeStartMode::Desktop,
        );
        let enabled_proxy = bifrost_core::ProxyBackup {
            enable: true,
            host: "127.0.0.1".to_string(),
            port: 9900,
            bypass: "localhost".to_string(),
        };
        let disabled_dormant = bifrost_core::ProxyBackup {
            enable: false,
            ..enabled_proxy.clone()
        };

        // Unsupported platform returns true without touching system proxy APIs.
        assert!(ensure_system_proxy_disabled_with(
            false,
            Some(&runtime),
            || panic!("must not inspect system proxy on unsupported platforms"),
            |_, _| panic!("must not disable system proxy on unsupported platforms"),
            || Ok(None),
        ));

        // Initial inspection error fails closed.
        assert!(!ensure_system_proxy_disabled_with(
            true,
            Some(&runtime),
            || Err(bifrost_core::BifrostError::Config("scutil failed".into())),
            |_, _| panic!("must not disable when initial read fails"),
            || Ok(None),
        ));

        // Disabled proxy succeeds without calling disable_if_matches.
        assert!(ensure_system_proxy_disabled_with(
            true,
            Some(&runtime),
            || Ok(disabled_dormant.clone()),
            |_, _| panic!("must not disable when proxy is already off"),
            || Ok(None),
        ));

        // IncompleteRestore succeeds only when ownership is retired AND live proxy is now off.
        let mut reads = vec![Ok(enabled_proxy.clone()), Ok(disabled_dormant.clone())].into_iter();
        assert!(ensure_system_proxy_disabled_with(
            true,
            Some(&runtime),
            || reads.next().unwrap(),
            |host, port| {
                assert_eq!((host, port), ("127.0.0.1", 9900));
                Err(bifrost_core::BifrostError::Config(
                    "IncompleteRestore: owned empty/zero dormant proxy fields are disabled".into(),
                ))
            },
            || Ok(None),
        ));

        // IncompleteRestore fails closed if post-restore live check fails or still shows active.
        let mut reads_err = vec![
            Ok(enabled_proxy.clone()),
            Err(bifrost_core::BifrostError::Config("readback failed".into())),
        ]
        .into_iter();
        assert!(!ensure_system_proxy_disabled_with(
            true,
            Some(&runtime),
            || reads_err.next().unwrap(),
            |_, _| {
                Err(bifrost_core::BifrostError::Config(
                    "IncompleteRestore: owned empty/zero dormant proxy fields are disabled".into(),
                ))
            },
            || Ok(None),
        ));

        // Empty isolated data dir has no managed proxy state and performs no OS mutation.
        let temp = tempfile::tempdir().expect("tempdir");
        assert!(read_managed_system_proxy_ownership(temp.path())
            .unwrap()
            .is_none());
        assert!(recover_system_proxy_for_stop(temp.path()));
    }

    #[test]
    fn explicit_cli_stop_clears_only_cli_owned_upgrade_relaunch_marker() {
        let temp = tempfile::tempdir().expect("temp dir");
        let marker_path = temp.path().join("desktop-upgrade-relaunch.json");

        assert!(!clear_cli_owned_upgrade_relaunch_marker(temp.path()));

        std::fs::write(&marker_path, "not-json").expect("write invalid json");
        assert!(!clear_cli_owned_upgrade_relaunch_marker(temp.path()));
        assert!(marker_path.exists());

        std::fs::write(
            &marker_path,
            r#"{"schema_version":1,"old_core_pid":4321,"proxy_port":9900}"#,
        )
        .expect("write desktop-owned marker");
        assert!(
            !clear_cli_owned_upgrade_relaunch_marker(temp.path()),
            "desktop-owned relaunch marker must be preserved"
        );
        assert!(marker_path.exists());

        std::fs::write(
            &marker_path,
            r#"{"schema_version":1,"old_core_pid":null,"observed_external_core_pid":4321,"proxy_port":9900,"target_version":"0.0.208"}"#,
        )
        .expect("write cli-owned marker");
        assert!(
            clear_cli_owned_upgrade_relaunch_marker(temp.path()),
            "explicit CLI stop must clear an orphaned CLI-owned relaunch marker"
        );
        assert!(!marker_path.exists());

        assert!(should_clear_cli_upgrade_handoff_on_stop(
            StopSystemProxyMode::ForegroundCleanupBeforeStop,
            false,
        ));
        assert!(!should_clear_cli_upgrade_handoff_on_stop(
            StopSystemProxyMode::ForegroundCleanupBeforeStop,
            true,
        ));
        assert!(!should_clear_cli_upgrade_handoff_on_stop(
            StopSystemProxyMode::PreserveForRestart,
            false,
        ));
    }
}
