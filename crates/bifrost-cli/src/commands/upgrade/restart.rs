use super::*;

pub(super) fn prepare_running_proxy_marker(
    restart_hint: Option<RunningProxyHint>,
) -> Result<(), BifrostError> {
    prepare_running_proxy_marker_with(
        restart_hint,
        read_runtime_info(),
        is_process_running,
        |port| find_process_on_port(port).map(|listener| listener.pid),
        write_runtime_info,
    )
}

pub(super) fn prepare_running_proxy_marker_with(
    restart_hint: Option<RunningProxyHint>,
    runtime_info: Option<RuntimeInfo>,
    is_running: impl Fn(u32) -> bool,
    listener_pid: impl Fn(u16) -> Option<u32>,
    write_runtime: impl Fn(&RuntimeInfo) -> Result<(), BifrostError>,
) -> Result<(), BifrostError> {
    let Some(hint) = restart_hint else {
        return Ok(());
    };
    if !is_running(hint.pid) {
        return Err(BifrostError::Config(format!(
            "Admin restart hint process {} is no longer running",
            hint.pid
        )));
    }
    let matching_runtime = runtime_info
        .as_ref()
        .filter(|info| info.pid == hint.pid && info.port == hint.port);
    if let Some(info) = matching_runtime {
        if info.restartable_daemon()
            || crate::process::resolve_runtime_service_manager(info).is_some()
        {
            return Ok(());
        }
    }
    if listener_pid(hint.port) != Some(hint.pid) {
        return Err(BifrostError::Config(format!(
            "Admin restart hint no longer owns the live listener on port {}",
            hint.port
        )));
    }

    // A Web UI request issued by a CLI-owned foreground core must survive the
    // current terminal process exiting. Convert that exact, validated listener
    // to the detached-daemon restart contract before the updater stops it. The
    // desktop path never supplies a restart hint, so an App-owned core cannot be
    // reclassified or taken over here.
    let mut recovered = RuntimeInfo::new(
        hint.pid,
        hint.port,
        matching_runtime.and_then(|info| info.socks5_port),
        matching_runtime
            .and_then(|info| info.host.clone())
            .or_else(|| Some("127.0.0.1".to_string())),
        RuntimeStartMode::Daemon,
    );
    recovered.started_at_ms = matching_runtime.and_then(|info| info.started_at_ms);
    recovered.binary_path = matching_runtime.and_then(|info| info.binary_path.clone());
    recovered.system_proxy_enabled = matching_runtime.and_then(|info| info.system_proxy_enabled);
    recovered.system_proxy_config_revision =
        matching_runtime.and_then(|info| info.system_proxy_config_revision);
    recovered.system_proxy_bypass =
        matching_runtime.and_then(|info| info.system_proxy_bypass.clone());
    recovered.listener_mode = matching_runtime.and_then(|info| info.listener_mode);
    if let Some(info) = matching_runtime {
        recovered.launch = info.launch.clone();
    }
    write_runtime(&recovered)?;
    println!(
        "{}",
        format!(
            "  Recovered missing runtime markers from the live Admin listener on port {}.",
            recovered.port
        )
        .bright_cyan()
    );
    Ok(())
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn format_cua_helper_upgrade_notice(
    outcome: bifrost_automation::config::Result<
        Option<bifrost_automation::computer::CuaHelperUpgradeAction>,
    >,
) -> Option<String> {
    use bifrost_automation::computer::{CuaHelperUpgradeAction, CUA_HELPER_PROTOCOL_VERSION};
    match outcome {
        Ok(Some(CuaHelperUpgradeAction::Reused(status))) => {
            let proto = status
                .protocol_version
                .unwrap_or(CUA_HELPER_PROTOCOL_VERSION);
            let ver = status
                .bundle_version
                .as_deref()
                .map(|v| format!("v{v}, "))
                .unwrap_or_default();
            Some(format!(
                "✓ Reusing existing Bifrost Computer Use helper ({ver}protocol v{proto}) to preserve macOS permissions."
            ))
        }
        Ok(Some(CuaHelperUpgradeAction::Refreshed(status))) => {
            let state = if status.running {
                "restarted"
            } else {
                "refreshed"
            };
            let proto = status.required_protocol_version;
            let ver = status
                .bundle_version
                .as_deref()
                .map(|v| format!("v{v}, "))
                .unwrap_or_default();
            if status.running && status.accessibility_trusted && status.screen_recording_granted {
                Some(format!(
                    "✓ Bifrost Computer Use helper {state} ({ver}protocol v{proto}, macOS permissions intact)."
                ))
            } else {
                Some(format!(
                    "✓ Bifrost Computer Use helper {state} ({ver}protocol v{proto}). If macOS reset Accessibility or Screen Recording permissions, run `bifrost remote setup --launch-helper --open` to re-authorize."
                ))
            }
        }
        Ok(None) => None,
        Err(err) => Some(format!(
            "⚠ Binary upgraded, but refreshing Bifrost Computer Use.app failed: {err} (run `bifrost remote setup --install-helper --launch-helper --open`)"
        )),
    }
}

#[cfg(target_os = "macos")]
fn maybe_refresh_cua_helper_after_upgrade(restart_executable: &Path) {
    if cfg!(test) {
        return;
    }
    if let Ok(data_dir) = get_bifrost_dir() {
        let outcome =
            bifrost_automation::computer::helper_protocol::refresh_cua_helper_after_upgrade(
                &data_dir,
                restart_executable,
            );
        if let Some(msg) = format_cua_helper_upgrade_notice(outcome) {
            println!("{msg}");
        }
    }
}

pub(super) fn maybe_restart_running_proxy(restart_executable: &Path) -> Result<(), BifrostError> {
    #[cfg(target_os = "macos")]
    maybe_refresh_cua_helper_after_upgrade(restart_executable);
    let runtime_info = read_runtime_info();
    if !cli_owns_runtime_restart(runtime_info.as_ref()) {
        println!(
            "{}",
            "  Running proxy is owned by the desktop app; leaving restart to the app handoff."
                .bright_cyan()
        );
        return Ok(());
    }
    let pid = match read_pid() {
        Some(pid) if is_process_running(pid) => pid,
        _ => return Ok(()),
    };

    if let Some(service_manager) =
        crate::process::resolve_pid_service_manager(pid, runtime_info.as_ref())
    {
        return handle_supervised_upgrade_restart(
            pid,
            runtime_info.as_ref(),
            &service_manager,
            restart_executable,
            crate::process::restart_systemd_service,
        );
    }

    println!();
    println!(
        "{}",
        format!("  Detected running Bifrost proxy (PID: {})", pid)
            .bright_yellow()
            .bold()
    );

    println!("{}", "  Auto-restarting the running proxy...".bright_cyan());

    // Reject unreadable preferences or unrecoverable env-configured listener
    // settings before stopping a working runtime.
    restart_system_proxy_config(runtime_info.as_ref())?;
    let data_dir = get_bifrost_dir()?;
    let preserved_env =
        crate::process::load_preserved_runtime_env_for_restart(&data_dir, runtime_info.as_ref())?;

    println!("{}", "  Stopping current proxy...".bright_cyan());
    crate::commands::upgrade_background::report_restarting_preserving_desktop_handoff(
        desktop_handoff_scheduled(),
    );
    crate::commands::stop::run_stop_for_restart()
        .map_err(|e| BifrostError::Config(format!("Failed to stop running proxy: {}", e)))?;

    let restart_source = runtime_info
        .as_ref()
        .map(RestartArgsSource::Runtime)
        .unwrap_or(RestartArgsSource::DefaultConfig);
    let restart_ports = restart_ports_from_runtime(runtime_info.as_ref());

    wait_for_restart_ports_release(&restart_ports)?;
    // Read again after shutdown so toggles accepted during the stop are not
    // replaced by the startup snapshot. OS suspension is never user intent.
    let restart_system_proxy = restart_system_proxy_config(runtime_info.as_ref())?;
    let args = build_restart_args(restart_source, Some(&restart_system_proxy));

    println!(
        "{} {} {}",
        "  Starting proxy with:".bright_cyan(),
        restart_executable.display(),
        args.join(" ")
    );

    let mut restart_command = Command::new(restart_executable);
    crate::process::apply_preserved_runtime_env(&mut restart_command, &preserved_env);
    set_restart_intent_revision(
        &mut restart_command,
        Some(restart_system_proxy.intent_revision),
    );
    let status = restart_command
        .args(&args)
        // The proxy we are restarting from may itself be a detached daemon child,
        // in which case it carries BIFROST_DETACHED_DAEMON_CHILD=1 in its env. That
        // var is inherited by this upgrade process (and by an admin-spawned
        // self-update). If we let the restart command inherit it, `start -d` would
        // think it is *already* the detached child and run in the FOREGROUND,
        // blocking this `.status()` call forever (the upgrade hangs at
        // "restarting"). Strip it so the restart spawns a fresh, properly detached
        // daemon and returns control here.
        .env_remove(crate::commands::start::DETACHED_DAEMON_CHILD_ENV)
        .env_remove(crate::commands::start::DESKTOP_CORE_ENV)
        .env_remove(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV)
        .status()
        .map_err(BifrostError::Io)?;

    if status.success() {
        println!(
            "{}",
            "✓ Proxy restarted successfully with the new version!"
                .bright_green()
                .bold()
        );
    } else {
        return Err(BifrostError::Config(
            "Failed to restart proxy after upgrade. Please start manually with: bifrost start -d"
                .to_string(),
        ));
    }

    Ok(())
}

pub(super) fn handle_supervised_upgrade_restart(
    pid: u32,
    runtime: Option<&RuntimeInfo>,
    service_manager: &crate::process::RuntimeServiceManager,
    restart_executable: &Path,
    restart_service: impl FnOnce(&crate::process::RuntimeServiceManager) -> Result<(), BifrostError>,
) -> Result<(), BifrostError> {
    match crate::process::plan_supervised_upgrade_restart(
        runtime,
        service_manager,
        restart_executable,
    ) {
        crate::process::SupervisedUpgradeRestartPlan::SkipDifferentExecutable {
            unit_display,
            running_binary,
            upgraded_binary,
            restart_command,
        } => {
            println!();
            println!(
                "{}",
                format!(
                    "  Running proxy (PID: {}) is managed by systemd ({}) using {}, not {}.",
                    pid,
                    unit_display,
                    running_binary.display(),
                    upgraded_binary.display()
                )
                .bright_yellow()
            );
            println!(
                "{}",
                format!(
                    "  Leaving the systemd service running so its Environment/EnvironmentFile configuration stays intact. Update the unit binary and run `{}` when ready.",
                    restart_command
                )
                .bright_cyan()
            );
            Ok(())
        }
        crate::process::SupervisedUpgradeRestartPlan::DelegateToServiceManager { manager } => {
            println!();
            println!(
                "{}",
                format!(
                    "  Detected systemd-managed Bifrost service ({}, PID: {}); restarting via systemd to preserve its environment...",
                    manager.unit_display(),
                    pid
                )
                .bright_cyan()
            );
            match restart_service(&manager) {
                Ok(()) => {
                    println!(
                        "{}",
                        format!(
                            "✓ Restarted systemd service {} with the new version!",
                            manager.unit_display()
                        )
                        .bright_green()
                        .bold()
                    );
                }
                Err(error) => {
                    println!(
                        "{}",
                        format!(
                            "⚠ Binary upgraded, but systemd service was left untouched: {error}"
                        )
                        .bright_yellow()
                    );
                }
            }
            Ok(())
        }
    }
}

pub(super) fn cli_owns_runtime_restart(runtime_info: Option<&RuntimeInfo>) -> bool {
    runtime_info
        .map(|info| info.start_mode != RuntimeStartMode::Desktop)
        .unwrap_or(true)
}

#[cfg(windows)]
pub(super) fn maybe_restart_running_proxy_after_windows_deferred_install(
    deferred_install: WindowsDeferredInstall,
    restart_proxy: bool,
    expected_cli_port: Option<u16>,
) -> Result<(), BifrostError> {
    let staged_binary = deferred_install.staged_binary.clone();
    let result = restart_proxy_after_windows_deferred_install(
        deferred_install,
        restart_proxy,
        expected_cli_port,
    );
    cleanup_staged_binary_after_schedule(&staged_binary, result)
}

#[cfg(windows)]
fn restart_proxy_after_windows_deferred_install(
    deferred_install: WindowsDeferredInstall,
    restart_proxy: bool,
    expected_cli_port: Option<u16>,
) -> Result<(), BifrostError> {
    if let Some(port) = expected_cli_port {
        live_cli_runtime_for_handoff(port)?;
    }
    let data_dir = get_bifrost_dir()?;
    let runtime_info = read_runtime_info();
    if !restart_proxy || !cli_owns_runtime_restart(runtime_info.as_ref()) {
        stop_tray_helper_before_windows_deferred_install(&data_dir);
        schedule_windows_deferred_install(deferred_install, None, None)?;
        println!(
            "{}",
            "✓ Upgrade replacement scheduled; runtime restart remains owned by the desktop app."
                .bright_green()
        );
        return Ok(());
    }
    let pid = match read_pid() {
        Some(pid) if is_process_running(pid) => Some(pid),
        _ => None,
    };

    let Some(pid) = pid else {
        if expected_cli_port.is_some() {
            return Err(BifrostError::Config(
                "CLI owner exited during upgrade; refusing Desktop continuation".to_string(),
            ));
        }
        stop_tray_helper_before_windows_deferred_install(&data_dir);
        schedule_windows_deferred_install(deferred_install, None, None)?;
        println!(
            "{}",
            "✓ Upgrade replacement scheduled and will finish after this process exits."
                .bright_green()
                .bold()
        );
        return Ok(());
    };
    println!();
    println!(
        "{}",
        format!("  Detected running Bifrost proxy (PID: {})", pid)
            .bright_yellow()
            .bold()
    );

    println!(
        "{}",
        "  Auto-restarting the running proxy so Windows can replace bifrost.exe...".bright_cyan()
    );

    // Reject unreadable preferences or unrecoverable env-configured listener
    // settings before stopping a working runtime.
    restart_system_proxy_config(runtime_info.as_ref())?;
    let preserved_env =
        crate::process::load_preserved_runtime_env_for_restart(&data_dir, runtime_info.as_ref())?;

    println!("{}", "  Stopping current proxy...".bright_cyan());
    crate::commands::upgrade_background::report_restarting_preserving_desktop_handoff(
        desktop_handoff_scheduled(),
    );
    crate::commands::stop::run_stop_for_restart()
        .map_err(|e| BifrostError::Config(format!("Failed to stop running proxy: {}", e)))?;

    let restart_source = runtime_info
        .as_ref()
        .map(RestartArgsSource::Runtime)
        .unwrap_or(RestartArgsSource::DefaultConfig);
    let restart_ports = restart_ports_from_runtime(runtime_info.as_ref());

    wait_for_restart_ports_release(&restart_ports)?;
    // Read again after shutdown so toggles accepted during the stop are not
    // replaced by the startup snapshot. OS suspension is never user intent.
    let restart_system_proxy = restart_system_proxy_config(runtime_info.as_ref())?;
    let args = build_restart_args(restart_source, Some(&restart_system_proxy));
    stop_tray_helper_before_windows_deferred_install(&data_dir);

    println!(
        "{} {} {}",
        "  Scheduling proxy restart with:".bright_cyan(),
        deferred_install.target_path.display(),
        args.join(" ")
    );

    schedule_windows_deferred_install_with_env(
        deferred_install,
        Some(&args),
        Some(restart_system_proxy.intent_revision),
        &preserved_env,
    )?;
    println!(
        "{}",
        "✓ Proxy restart scheduled with the new version after this process exits."
            .bright_green()
            .bold()
    );

    Ok(())
}

#[cfg(windows)]
pub(super) fn stop_tray_helper_before_windows_deferred_install(data_dir: &Path) {
    println!(
        "{}",
        "  Stopping tray helper so Windows can replace bifrost.exe...".bright_cyan()
    );
    crate::commands::tray_launcher::stop_tray_helper(data_dir);
}

#[cfg(windows)]
pub(super) fn schedule_windows_deferred_install(
    deferred_install: WindowsDeferredInstall,
    restart_args: Option<&[String]>,
    intent_revision: Option<u64>,
) -> Result<(), BifrostError> {
    let empty_env = std::collections::BTreeMap::new();
    schedule_windows_deferred_install_with_env(
        deferred_install,
        restart_args,
        intent_revision,
        &empty_env,
    )
}

#[cfg(windows)]
pub(super) fn schedule_windows_deferred_install_with_env(
    deferred_install: WindowsDeferredInstall,
    restart_args: Option<&[String]>,
    intent_revision: Option<u64>,
    preserved_env: &std::collections::BTreeMap<String, String>,
) -> Result<(), BifrostError> {
    let result = schedule_windows_deferred_install_via_staged_binary(
        &deferred_install,
        restart_args,
        std::process::id(),
        intent_revision,
        preserved_env,
    );
    cleanup_staged_binary_after_schedule(&deferred_install.staged_binary, result)
}

#[cfg(windows)]
fn schedule_windows_deferred_install_via_staged_binary(
    deferred_install: &WindowsDeferredInstall,
    restart_args: Option<&[String]>,
    parent_pid: u32,
    intent_revision: Option<u64>,
    preserved_env: &std::collections::BTreeMap<String, String>,
) -> Result<(), BifrostError> {
    let deferred_status_path = env::var_os(DESKTOP_MANAGED_DEFERRED_STATUS_ENV).map(PathBuf::from);
    let target_dir = deferred_install.target_path.parent().ok_or_else(|| {
        BifrostError::Config(format!(
            "Cannot determine install directory for {}",
            deferred_install.target_path.display()
        ))
    })?;
    let handoff_ready_path =
        target_dir.join(format!(".bifrost-upgrade-handoff.{parent_pid}.ready"));
    remove_windows_upgrade_file_with_retry(&handoff_ready_path)?;
    let args = windows_upgrade_handoff_args(
        deferred_install,
        restart_args,
        parent_pid,
        deferred_status_path.as_deref(),
        &handoff_ready_path,
    );
    let mut command = Command::new(&deferred_install.staged_binary);
    // Preserve env-configured listener variables in process memory (never
    // writing secrets to the PowerShell scratch files) so the restarted proxy
    // inherits them across the handoff.
    crate::process::apply_preserved_runtime_env(&mut command, preserved_env);
    // The staged helper, PowerShell and final start child inherit this exact
    // source revision, so later user toggles supersede automatic restart flags.
    set_restart_intent_revision(&mut command, intent_revision);
    command
        .args(&args)
        .stdin(Stdio::null())
        // Do not use piped output for this short-lived handoff process. The
        // staged target and its PowerShell descendant must outlive this updater,
        // so every inherited standard handle is detached from the caller.
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove(crate::commands::start::DETACHED_DAEMON_CHILD_ENV)
        .env_remove(crate::commands::start::DESKTOP_CORE_ENV)
        .env_remove(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV);

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);

    let mut child =
        spawn_windows_upgrade_handoff_with_retry(|| command.spawn()).map_err(BifrostError::Io)?;
    let outcome = wait_for_windows_upgrade_handoff_ready_with(
        WINDOWS_UPGRADE_HANDOFF_READY_MAX_ATTEMPTS,
        || handoff_ready_file_is_set(&handoff_ready_path),
        || child.try_wait(),
        |status| status.success(),
        thread::sleep,
    )
    .map_err(BifrostError::Io)?;
    match outcome {
        WindowsUpgradeHandoffReady::Ready => {}
        WindowsUpgradeHandoffReady::Failed(status) => {
            let _ = remove_windows_upgrade_file_with_retry(&handoff_ready_path);
            return Err(BifrostError::Config(format!(
                "staged Windows upgrade handoff failed with status {status}"
            )));
        }
        WindowsUpgradeHandoffReady::TimedOut(status) => {
            if status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let _ = remove_windows_upgrade_file_with_retry(&handoff_ready_path);
            return Err(BifrostError::Config(
                "staged Windows upgrade handoff did not start its deferred helper within 10 seconds"
                    .to_string(),
            ));
        }
    }
    remove_windows_upgrade_file_with_retry(&handoff_ready_path)?;
    mark_deferred_install_scheduled();
    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn windows_upgrade_handoff_args(
    deferred_install: &WindowsDeferredInstall,
    restart_args: Option<&[String]>,
    parent_pid: u32,
    deferred_status_path: Option<&Path>,
    handoff_ready_path: &Path,
) -> Vec<std::ffi::OsString> {
    let mut args = vec![
        "windows-upgrade-handoff".into(),
        "--parent-pid".into(),
        parent_pid.to_string().into(),
        "--pending-path".into(),
        deferred_install.staged_binary.as_os_str().to_owned(),
        "--target-path".into(),
        deferred_install.target_path.as_os_str().to_owned(),
        "--target-version".into(),
        deferred_install.target_version.clone().into(),
        "--handoff-ready-path".into(),
        handoff_ready_path.as_os_str().to_owned(),
    ];
    for restart_arg in restart_args.into_iter().flatten() {
        args.push("--restart-arg".into());
        args.push(restart_arg.into());
    }
    if let Some(path) = deferred_status_path {
        args.push("--deferred-status-path".into());
        args.push(path.as_os_str().to_owned());
    }
    args
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum WindowsUpgradeHandoffReady<T> {
    Ready,
    Failed(T),
    TimedOut(Option<T>),
}

#[cfg(any(windows, test))]
pub(super) fn wait_for_windows_upgrade_handoff_ready_with<T>(
    max_attempts: usize,
    mut is_ready: impl FnMut() -> io::Result<bool>,
    mut try_wait: impl FnMut() -> io::Result<Option<T>>,
    mut is_success: impl FnMut(&T) -> bool,
    mut sleep: impl FnMut(Duration),
) -> io::Result<WindowsUpgradeHandoffReady<T>> {
    let mut successful_exit = None;
    for _ in 0..max_attempts {
        if is_ready()? {
            return Ok(WindowsUpgradeHandoffReady::Ready);
        }
        if successful_exit.is_none() {
            if let Some(status) = try_wait()? {
                if !is_success(&status) {
                    return Ok(WindowsUpgradeHandoffReady::Failed(status));
                }
                successful_exit = Some(status);
            }
        }
        sleep(Duration::from_millis(WINDOWS_UPGRADE_HANDOFF_READY_POLL_MS));
    }
    Ok(WindowsUpgradeHandoffReady::TimedOut(successful_exit))
}

#[cfg(windows)]
fn handoff_ready_file_is_set(path: &Path) -> io::Result<bool> {
    match fs::read_to_string(path) {
        Ok(value) => Ok(value.trim() == "scheduled"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(any(windows, test))]
pub(super) fn spawn_windows_upgrade_handoff_with_retry<T>(
    mut spawn: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    for attempt in 0..WINDOWS_UPGRADE_CLEANUP_MAX_ATTEMPTS {
        match spawn() {
            Ok(output) => return Ok(output),
            Err(error)
                if matches!(error.raw_os_error(), Some(5 | 32 | 33))
                    && attempt + 1 < WINDOWS_UPGRADE_CLEANUP_MAX_ATTEMPTS =>
            {
                thread::sleep(Duration::from_millis(25 + (attempt as u64 % 10) * 10));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("bounded Windows handoff spawn loop always returns")
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn handle_windows_upgrade_handoff(
    parent_pid: u32,
    pending_path: PathBuf,
    target_path: PathBuf,
    target_version: String,
    restart_args: Vec<String>,
    deferred_status_path: Option<PathBuf>,
    handoff_ready_path: PathBuf,
) -> Result<(), BifrostError> {
    #[cfg(windows)]
    {
        validate_windows_upgrade_handoff_request(
            parent_pid,
            &pending_path,
            &target_path,
            &target_version,
            &env::current_exe().map_err(BifrostError::Io)?,
            &handoff_ready_path,
        )?;
        let deferred_install = WindowsDeferredInstall {
            staged_binary: pending_path,
            target_path,
            target_version,
        };
        let restart_args = (!restart_args.is_empty()).then_some(restart_args.as_slice());
        schedule_windows_deferred_install_inner(
            &deferred_install,
            restart_args,
            parent_pid,
            deferred_status_path,
            handoff_ready_path,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (
            parent_pid,
            pending_path,
            target_path,
            target_version,
            restart_args,
            deferred_status_path,
            handoff_ready_path,
        );
        Err(BifrostError::Config(
            "Windows upgrade handoff is only available on Windows".to_string(),
        ))
    }
}

#[cfg(any(windows, test))]
pub(super) fn validate_windows_upgrade_handoff_request(
    parent_pid: u32,
    pending_path: &Path,
    target_path: &Path,
    target_version: &str,
    current_exe: &Path,
    handoff_ready_path: &Path,
) -> Result<(), BifrostError> {
    if parent_pid == 0 {
        return Err(BifrostError::Config(
            "Windows upgrade handoff requires a non-zero parent PID".to_string(),
        ));
    }

    let target_version = target_version.trim();
    if target_version.is_empty()
        || target_version.len() > 128
        || !target_version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '+'))
    {
        return Err(BifrostError::Config(
            "Windows upgrade handoff received an invalid target version".to_string(),
        ));
    }

    let target_name = target_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            BifrostError::Config("Windows upgrade target has no valid file name".to_string())
        })?;
    if !target_name.eq_ignore_ascii_case("bifrost.exe") {
        return Err(BifrostError::Config(
            "Windows upgrade handoff may only replace bifrost.exe".to_string(),
        ));
    }
    let expected_pending_name = format!(".{target_name}.pending.{parent_pid}");
    if pending_path.file_name().and_then(|name| name.to_str())
        != Some(expected_pending_name.as_str())
    {
        return Err(BifrostError::Config(format!(
            "Windows upgrade staging file must be named {expected_pending_name}"
        )));
    }

    let pending_parent = pending_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            BifrostError::Config("Windows upgrade staging path has no parent directory".to_string())
        })?;
    let target_parent = target_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            BifrostError::Config("Windows upgrade target path has no parent directory".to_string())
        })?;
    let canonical_pending_parent = fs::canonicalize(pending_parent).map_err(BifrostError::Io)?;
    let canonical_target_parent = fs::canonicalize(target_parent).map_err(BifrostError::Io)?;
    if canonical_pending_parent != canonical_target_parent {
        return Err(BifrostError::Config(
            "Windows upgrade staging and target paths must share the same directory".to_string(),
        ));
    }
    let handoff_ready_parent = handoff_ready_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| {
            BifrostError::Config(
                "Windows upgrade handoff ready path has no parent directory".to_string(),
            )
        })?;
    let canonical_handoff_ready_parent =
        fs::canonicalize(handoff_ready_parent).map_err(BifrostError::Io)?;
    let expected_handoff_ready_name = format!(".bifrost-upgrade-handoff.{parent_pid}.ready");
    if canonical_handoff_ready_parent != canonical_target_parent
        || handoff_ready_path
            .file_name()
            .and_then(|name| name.to_str())
            != Some(expected_handoff_ready_name.as_str())
    {
        return Err(BifrostError::Config(format!(
            "Windows upgrade handoff ready path must be {expected_handoff_ready_name} beside bifrost.exe"
        )));
    }

    let canonical_pending = fs::canonicalize(pending_path).map_err(BifrostError::Io)?;
    let canonical_current_exe = fs::canonicalize(current_exe).map_err(BifrostError::Io)?;
    if canonical_pending != canonical_current_exe {
        return Err(BifrostError::Config(
            "Windows upgrade handoff must run from the staged replacement binary".to_string(),
        ));
    }

    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn cleanup_staged_binary_after_schedule<T>(
    staged_binary: &Path,
    result: Result<T, BifrostError>,
) -> Result<T, BifrostError> {
    match result {
        Ok(value) => Ok(value),
        Err(schedule_error) => match remove_windows_upgrade_file_with_retry(staged_binary) {
            Ok(()) => Err(schedule_error),
            Err(cleanup_error) => Err(BifrostError::Config(format!(
                "{schedule_error}; additionally failed to clean staged Windows upgrade binary: {cleanup_error}"
            ))),
        },
    }
}

#[cfg(any(windows, test))]
pub(super) fn cleanup_windows_upgrade_artifacts(paths: &[&Path]) -> Result<(), BifrostError> {
    let mut failures = Vec::new();
    for path in paths {
        if let Err(error) = remove_windows_upgrade_file_with_retry(path) {
            failures.push(error.to_string());
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(BifrostError::Config(failures.join("; ")))
    }
}

#[cfg(windows)]
fn schedule_windows_deferred_install_inner(
    deferred_install: &WindowsDeferredInstall,
    restart_args: Option<&[String]>,
    parent_pid: u32,
    deferred_status_path: Option<PathBuf>,
    handoff_ready_path: PathBuf,
) -> Result<(), BifrostError> {
    let target_dir = deferred_install
        .target_path
        .parent()
        .ok_or_else(|| {
            BifrostError::Config(format!(
                "Cannot determine install directory for {}",
                deferred_install.target_path.display()
            ))
        })?
        .to_path_buf();
    let suffix = parent_pid.to_string();
    let script_path = target_dir.join(format!(".bifrost-upgrade-{}.ps1", suffix));
    let args_path = target_dir.join(format!(".bifrost-upgrade-{}.args", suffix));
    let log_path = target_dir.join(format!(".bifrost-upgrade-{}.log", suffix));
    let ready_path = target_dir.join(format!(".bifrost-upgrade-{}.ok", suffix));
    let progress_dir = get_bifrost_dir()?;
    let progress_path = progress_dir.join(bifrost_core::upgrade_progress::PROGRESS_FILE_NAME);
    let progress_snapshot = bifrost_core::upgrade_progress::read_progress(&progress_dir);
    let progress_source = progress_snapshot.source.unwrap_or_default();
    let publish_progress =
        !crate::commands::upgrade_background::parent_upgrade_lock_is_valid(&progress_dir);

    let setup_result = (|| -> Result<(), BifrostError> {
        if let Some(args) = restart_args {
            fs::write(&args_path, args.join("\n")).map_err(BifrostError::Io)?;
        } else {
            let _ = fs::remove_file(&args_path);
        }

        fs::write(
        &script_path,
        concat!(r#"
param(
  [int]$ParentPid,
  [string]$PendingPath,
  [string]$TargetPath,
  [string]$RestartArgsPath,
  [string]$ReadyPath,
  [string]$StatusPath,
  [string]$HandoffReadyPath,
  [string]$LogPath,
  [string]$ProgressPath,
  [string]$TargetVersion,
  [string]$Source,
  [int]$PublishProgress
)

$ErrorActionPreference = "Stop"
$postRestartDesktop = $env:BIFROST_WINDOWS_POST_RESTART_DESKTOP_INTERNAL
Remove-Item Env:BIFROST_WINDOWS_POST_RESTART_DESKTOP_INTERNAL -ErrorAction SilentlyContinue
$expectedCliPort = $env:BIFROST_WINDOWS_EXPECTED_CLI_PORT_INTERNAL
Remove-Item Env:BIFROST_WINDOWS_EXPECTED_CLI_PORT_INTERNAL -ErrorAction SilentlyContinue
function Write-UpgradeLog([string]$Message) {
  $timestamp = (Get-Date).ToString("o")
  Add-Content -LiteralPath $LogPath -Value "$timestamp $Message"
}

function Write-DeferredStatus([string]$Status) {
  if (-not $StatusPath) { return }
  $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
  $statusTmpPath = "$StatusPath.tmp.$PID"
  try {
    [System.IO.File]::WriteAllText($statusTmpPath, $Status, $utf8NoBom)
    Invoke-FileOperationWithRetry "publishing deferred status" {
      Move-Item -LiteralPath $statusTmpPath -Destination $StatusPath -Force
    }
  } finally {
    Remove-Item -LiteralPath $statusTmpPath -Force -ErrorAction SilentlyContinue
  }
}

function Invoke-FileOperationWithRetry([string]$Description, [scriptblock]$Operation) {
  for ($attempt = 0; $attempt -lt 240; $attempt++) {
    try {
      & $Operation
      return
    } catch {
      $win32Code = $_.Exception.HResult -band 0xFFFF
      if (($win32Code -notin @(5, 32, 33)) -or $attempt -eq 239) { throw }
      Write-UpgradeLog "retrying $Description after Windows file sharing error $win32Code"
      Start-Sleep -Milliseconds (25 + (($attempt % 10) * 10))
    }
  }
}

function Read-JsonWithRetry([string]$Path) {
  for ($attempt = 0; $attempt -lt 100; $attempt++) {
    try {
      return Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json
    } catch {
      $win32Code = $_.Exception.HResult -band 0xFFFF
      if (($win32Code -notin @(5, 32, 33)) -or $attempt -eq 99) { throw }
      Start-Sleep -Milliseconds (2 + ($attempt % 7))
    }
  }
}

function Write-UpgradeProgress([string]$Phase, [string]$Message, [string]$ErrorMessage) {
  if ($PublishProgress -eq 0) {
    return
  }
  try {
    $previous = $null
    if ($ProgressPath -and (Test-Path -LiteralPath $ProgressPath)) {
      try {
        $previous = Read-JsonWithRetry $ProgressPath
      } catch {
        Write-UpgradeLog "WARNING: ignoring unreadable previous progress: $($_.Exception.Message)"
      }
    }
    $progress = [ordered]@{
      phase = $Phase
      percent = $null
      message = $Message
      target_version = if ($TargetVersion) { $TargetVersion } elseif ($previous -and $previous.target_version) { $previous.target_version } else { $null }
      source = if ($Source) { $Source } elseif ($previous -and $previous.source) { $previous.source } else { $null }
      error = if ($ErrorMessage) { $ErrorMessage } else { $null }
      updated_at = (Get-Date).ToUniversalTime().ToString("o")
    }
    $tmpPath = "$ProgressPath.tmp.$PID.$([Guid]::NewGuid().ToString('N'))"
    try {
      $json = $progress | ConvertTo-Json -Depth 4
      $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
      [System.IO.File]::WriteAllText($tmpPath, $json, $utf8NoBom)
      for ($attempt = 0; $attempt -lt 100; $attempt++) {
        try {
          Move-Item -LiteralPath $tmpPath -Destination $ProgressPath -Force
          break
        } catch {
          $win32Code = $_.Exception.HResult -band 0xFFFF
          if (($win32Code -notin @(5, 32, 33)) -or $attempt -eq 99) { throw }
          Start-Sleep -Milliseconds (2 + ($attempt % 7))
        }
      }
    } finally {
      Remove-Item -LiteralPath $tmpPath -Force -ErrorAction SilentlyContinue
    }
  } catch {
    Write-UpgradeLog "WARNING: failed to write progress: $($_.Exception.Message)"
  }
}

function Wait-TargetPathWritable([string]$Path, [int]$TimeoutSeconds) {
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  while ((Get-Date) -lt $deadline) {
    try {
      if (Test-Path -LiteralPath $Path) {
        $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
        $stream.Close()
      }
      return
    } catch {
      Write-UpgradeProgress "restarting" "Waiting for the old CLI to exit..." $null
      Start-Sleep -Milliseconds 500
    }
  }
  throw "target binary is still locked: $Path"
}

"#, include_str!("windows_parent_wait.ps1"), r#"
$backupPath = "$TargetPath.upgrade-backup"
$replacementVerified = $false

try {
  $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
  [System.IO.File]::WriteAllText($HandoffReadyPath, "scheduled", $utf8NoBom)
  Write-DeferredStatus "pending:$PID"
  Write-UpgradeLog "waiting for parent pid $ParentPid"
  Wait-UpgradeParentExit $ParentPid 120000

  Write-UpgradeProgress "restarting" "Finalizing upgrade..." $null
  Write-UpgradeLog "waiting for target binary to become writable"
  Wait-TargetPathWritable $TargetPath 120

  if (Test-Path -LiteralPath $backupPath) {
    Write-UpgradeLog "recovering interrupted replacement from $backupPath"
    if (Test-Path -LiteralPath $TargetPath) {
      Invoke-FileOperationWithRetry "removing interrupted target" {
        Remove-Item -LiteralPath $TargetPath -Force
      }
    }
    Invoke-FileOperationWithRetry "restoring interrupted backup" {
      Move-Item -LiteralPath $backupPath -Destination $TargetPath -Force
    }
  }

  Write-UpgradeLog "replacing $TargetPath"
  if (Test-Path -LiteralPath $TargetPath) {
    Invoke-FileOperationWithRetry "creating CLI backup" {
      Copy-Item -LiteralPath $TargetPath -Destination $backupPath -Force
    }
    Invoke-FileOperationWithRetry "removing old CLI" {
      Remove-Item -LiteralPath $TargetPath -Force
    }
  }
  Invoke-FileOperationWithRetry "installing replacement CLI" {
    Move-Item -LiteralPath $PendingPath -Destination $TargetPath -Force
  }

  $versionOutput = ((& $TargetPath --version 2>&1) | Out-String).Trim()
  if ($LASTEXITCODE -ne 0) {
    throw "installed CLI version check exited with code $LASTEXITCODE"
  }
  if ($TargetVersion) {
    $normalizedTarget = $TargetVersion.TrimStart("v")
    $targetPattern = "(^|\s)v?$([Regex]::Escape($normalizedTarget))(\s|$)"
    if ($versionOutput -notmatch $targetPattern) {
      throw "installed CLI reports '$versionOutput' instead of target v$normalizedTarget"
    }
  }
  $replacementVerified = $true

  Write-UpgradeLog "installing Bifrost skills"
  $skillChild = Start-Process -FilePath $TargetPath -ArgumentList @("install-skill", "--tool", "all", "-y") -NoNewWindow -PassThru -Wait
  if ($skillChild.ExitCode -ne 0) {
    Write-UpgradeLog "WARNING: skill installation exited with code $($skillChild.ExitCode)"
  }

  if ($RestartArgsPath -and (Test-Path -LiteralPath $RestartArgsPath)) {
    $restartArgs = [System.IO.File]::ReadAllLines($RestartArgsPath)
    if ($restartArgs.Count -gt 0) {
      Write-UpgradeLog "starting $TargetPath $($restartArgs -join ' ')"
      $child = Start-Process -FilePath $TargetPath -ArgumentList $restartArgs -NoNewWindow -PassThru -Wait
      if ($child.ExitCode -ne 0) {
        throw "restart command exited with code $($child.ExitCode)"
      }
    }
  }

  if ($postRestartDesktop) {
    $env:BIFROST_WINDOWS_EXPECTED_CLI_PORT_INTERNAL = $expectedCliPort
    $env:BIFROST_WINDOWS_REQUIRE_DESKTOP_INTERNAL = if ($postRestartDesktop -eq "required") { "1" } else { "0" }
    $env:BIFROST_DESKTOP_MANAGED_UPGRADE_SKIP_RESTART = "1"
    $env:BIFROST_DESKTOP_MANAGED_UPGRADE_TARGET_VERSION = $TargetVersion
    $env:BIFROST_EXTERNAL_CLI_WORKER = "0"
    Write-UpgradeLog "CLI restart ready; updating Desktop companion"
    & $TargetPath upgrade
    if ($LASTEXITCODE -ne 0) {
      throw "Desktop companion exited with code $LASTEXITCODE"
    }
  }

  Set-Content -LiteralPath $ReadyPath -Value "ok"
  Write-DeferredStatus "ok"
  Remove-Item -LiteralPath $backupPath -Force -ErrorAction SilentlyContinue
  Write-UpgradeProgress "completed" "Upgrade complete" $null
  Write-UpgradeLog "done"
  Remove-Item -LiteralPath $RestartArgsPath -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
  exit 0
} catch {
  $errorMessage = $_.Exception.Message
  if (-not $replacementVerified -and (Test-Path -LiteralPath $backupPath)) {
    try {
      if (Test-Path -LiteralPath $TargetPath) {
        Invoke-FileOperationWithRetry "removing failed replacement" {
          Remove-Item -LiteralPath $TargetPath -Force
        }
      }
      Invoke-FileOperationWithRetry "restoring previous CLI" {
        Move-Item -LiteralPath $backupPath -Destination $TargetPath -Force
      }
      Write-UpgradeLog "restored previous CLI after replacement failure"
    } catch {
      Write-UpgradeLog "ERROR: failed to restore previous CLI: $($_.Exception.Message)"
    }
  }
  if (Test-Path -LiteralPath $PendingPath) {
    try {
      Invoke-FileOperationWithRetry "removing failed replacement staging file" {
        Remove-Item -LiteralPath $PendingPath -Force
      }
      Write-UpgradeLog "removed failed replacement staging file"
    } catch {
      Write-UpgradeLog "WARNING: failed to remove replacement staging file: $($_.Exception.Message)"
    }
  }
  Write-UpgradeProgress "failed" "Upgrade failed" $errorMessage
  Write-UpgradeLog "ERROR: $errorMessage"
  Remove-Item -LiteralPath $ReadyPath -Force -ErrorAction SilentlyContinue
  Write-DeferredStatus "error: $errorMessage"
  exit 1
} finally {
  # The deferred status write itself can fail when antivirus or another reader
  # briefly holds the file. Keep helper-owned scratch cleanup unconditional.
  foreach ($cleanupPath in @($RestartArgsPath, $ReadyPath, $HandoffReadyPath, $PSCommandPath)) {
    if (-not $cleanupPath) { continue }
    try {
      if (Test-Path -LiteralPath $cleanupPath) {
        Invoke-FileOperationWithRetry "removing helper scratch file" {
          Remove-Item -LiteralPath $cleanupPath -Force
        }
      }
    } catch {
      try {
        Write-UpgradeLog "WARNING: failed to remove helper scratch file ${cleanupPath}: $($_.Exception.Message)"
      } catch {}
    }
  }
  # The log is useful only while the helper is active. Remove it last so every
  # prior cleanup failure can still be diagnosed during the transaction while
  # successful and failed terminal states both leave no upgrade artifacts.
  if ($LogPath) {
    Remove-Item -LiteralPath $LogPath -Force -ErrorAction SilentlyContinue
  }
}
"#),
        )
        .map_err(BifrostError::Io)?;

        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script_path)
            .arg("-ParentPid")
            .arg(parent_pid.to_string())
            .arg("-PendingPath")
            .arg(&deferred_install.staged_binary)
            .arg("-TargetPath")
            .arg(&deferred_install.target_path)
            .arg("-RestartArgsPath")
            .arg(&args_path)
            .arg("-ReadyPath")
            .arg(&ready_path)
            .arg("-StatusPath")
            .arg(
                deferred_status_path
                    .as_deref()
                    .unwrap_or_else(|| Path::new("")),
            )
            .arg("-HandoffReadyPath")
            .arg(&handoff_ready_path)
            .arg("-LogPath")
            .arg(&log_path)
            .arg("-ProgressPath")
            .arg(&progress_path)
            .arg("-TargetVersion")
            .arg(&deferred_install.target_version)
            .arg("-Source")
            .arg(progress_source)
            .arg("-PublishProgress")
            .arg(if publish_progress { "1" } else { "0" })
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // The helper relaunches bifrost with `start -d`; strip the detached-daemon
            // marker so the relaunched proxy detaches properly instead of running in
            // the foreground (see the unix restart path for the full rationale).
            .env_remove(crate::commands::start::DETACHED_DAEMON_CHILD_ENV)
            .env_remove(crate::commands::start::DESKTOP_CORE_ENV)
            .env_remove(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV);

        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);

        if let Some(status_path) = &deferred_status_path {
            fs::write(status_path, "pending").map_err(BifrostError::Io)?;
        }
        command.spawn().map_err(BifrostError::Io)?;
        Ok(())
    })();
    if let Err(error) = setup_result {
        let mut cleanup_paths: Vec<&Path> = vec![
            script_path.as_path(),
            args_path.as_path(),
            ready_path.as_path(),
            log_path.as_path(),
            handoff_ready_path.as_path(),
        ];
        if let Some(status_path) = deferred_status_path.as_ref() {
            cleanup_paths.push(status_path.as_path());
        }
        if let Err(cleanup_error) = cleanup_windows_upgrade_artifacts(&cleanup_paths) {
            return Err(BifrostError::Config(format!(
                "{error}; additionally failed to clean Windows upgrade helper artifacts: {cleanup_error}"
            )));
        }
        return Err(error);
    }
    mark_deferred_install_scheduled();
    println!(
        "{} {}",
        "  Windows upgrade helper log:".dimmed(),
        log_path.display().to_string().dimmed()
    );
    Ok(())
}

pub(super) fn set_restart_intent_revision(command: &mut Command, revision: Option<u64>) {
    if let Some(revision) = revision {
        command.env(
            crate::process::SYSTEM_PROXY_INTENT_REVISION_ENV,
            revision.to_string(),
        );
    } else {
        command.env_remove(crate::process::SYSTEM_PROXY_INTENT_REVISION_ENV);
    }
}

#[cfg(test)]
pub(super) fn default_restart_system_proxy_config() -> Result<RestartSystemProxyConfig, BifrostError>
{
    restart_system_proxy_config(None)
}

fn restart_system_proxy_config(
    runtime: Option<&RuntimeInfo>,
) -> Result<RestartSystemProxyConfig, BifrostError> {
    let config = bifrost_storage::read_persisted_system_proxy_config(&get_bifrost_dir()?)?;
    Ok(resolved_restart_system_proxy_config(runtime, &config))
}

pub(super) fn resolved_restart_system_proxy_config(
    runtime: Option<&RuntimeInfo>,
    config: &bifrost_storage::NewSystemProxyConfig,
) -> RestartSystemProxyConfig {
    let (enabled, bypass) = crate::process::resolve_runtime_system_proxy_intent(runtime, config);
    RestartSystemProxyConfig {
        enabled,
        bypass,
        intent_revision: config.intent_revision,
    }
}

pub(super) fn restart_ports_from_runtime(
    runtime_info: Option<&crate::process::RuntimeInfo>,
) -> Vec<u16> {
    let Some(info) = runtime_info else {
        return vec![9900];
    };

    let mut ports = vec![info.port];
    if let Some(socks5_port) = info.socks5_port {
        if socks5_port != info.port {
            ports.push(socks5_port);
        }
    }
    ports
}

pub(super) fn wait_for_restart_ports_release(ports: &[u16]) -> Result<(), BifrostError> {
    for port in ports {
        wait_for_restart_port_release(*port)?;
    }
    Ok(())
}

#[cfg(any(unix, windows))]
pub(super) fn wait_for_restart_port_release(port: u16) -> Result<(), BifrostError> {
    let budget = Duration::from_secs(UPGRADE_RESTART_PORT_RELEASE_TIMEOUT_SECS);
    println!(
        "{}",
        format!(
            "  Waiting for proxy port {} to be released before restart...",
            port
        )
        .bright_cyan()
    );

    if crate::process::wait_for_port_released(port, budget) {
        return Ok(());
    }

    if let Ok(data_dir) = crate::config::get_bifrost_dir() {
        if let Err(error) = bifrost_core::SystemProxyManager::recover_from_crash(&data_dir) {
            eprintln!("Failed to recover system proxy after aborted upgrade restart: {error}");
        }
        let _ = bifrost_core::consume_system_proxy_shutdown_mode(&data_dir);
    }

    let holder = find_process_on_port(port)
        .map(|info| format!(" Current listener: {} (PID {}).", info.name, info.pid))
        .unwrap_or_else(|| " No listener was visible when reporting.".to_string());

    #[cfg(windows)]
    let hint = format!(
        "Run `netstat -ano | findstr :{}` to find the owning PID, then run `bifrost start -d` after the port is free.",
        port
    );
    #[cfg(unix)]
    let hint = format!(
        "Try `lsof -nP -iTCP:{} -sTCP:LISTEN` and then run `bifrost start -d` after the port is free.",
        port
    );

    Err(BifrostError::Network(format!(
        "Proxy port {} was still occupied after {}s, so upgrade did not start a replacement daemon to avoid a bind failure.{} {}",
        port, UPGRADE_RESTART_PORT_RELEASE_TIMEOUT_SECS, holder, hint
    )))
}

#[cfg(not(any(unix, windows)))]
pub(super) fn wait_for_restart_port_release(_port: u16) -> Result<(), BifrostError> {
    Ok(())
}

pub(super) fn build_restart_args(
    source: RestartArgsSource<'_>,
    desired_system_proxy: Option<&RestartSystemProxyConfig>,
) -> Vec<String> {
    let mut args = vec![
        "start".to_string(),
        "-d".to_string(),
        "-y".to_string(),
        "--skip-cert-check".to_string(),
    ];

    if let RestartArgsSource::Runtime(info) = source {
        args.push("-p".to_string());
        args.push(info.port.to_string());

        if let Some(ref host) = info.host {
            args.push("--host".to_string());
            args.push(host.clone());
        }

        if let Some(socks5_port) = info.socks5_port {
            args.push("--socks5-port".to_string());
            args.push(socks5_port.to_string());
        }

        args.extend(crate::process::runtime_launch_extra_args(info));
    }

    let (enabled, bypass) = if let Some(intent) = desired_system_proxy {
        (intent.enabled, Some(intent.bypass.clone()))
    } else if let RestartArgsSource::Runtime(info) = source {
        (
            info.system_proxy_enabled.unwrap_or(false),
            info.system_proxy_bypass.clone(),
        )
    } else {
        (false, None)
    };
    if enabled {
        args.push("--system-proxy".to_string());
        if let Some(bypass) = bypass {
            args.push("--proxy-bypass".to_string());
            args.push(bypass);
        }
    } else {
        args.push("--no-system-proxy".to_string());
    }

    args
}

pub(super) fn live_cli_runtime_for_handoff(port: u16) -> Result<RuntimeInfo, BifrostError> {
    read_runtime_info()
        .filter(|runtime| runtime.port == port && cli_owns_runtime_restart(Some(runtime)))
        .filter(|runtime| {
            crate::process::discover_bifrost_runtime(port)
                .is_some_and(|observed| observed.pid == runtime.pid)
        })
        .ok_or_else(|| BifrostError::Config(format!(
            "CLI owner on port {port} disappeared or changed during upgrade; refusing Desktop continuation"
        )))
}

pub(super) fn update_desktop_companion(
    executable: &Path,
    target_version: &str,
    behavior: UpgradeBehavior,
) -> Result<(), BifrostError> {
    update_desktop_companion_with_package(executable, target_version, behavior, None)
}

pub(super) fn update_desktop_companion_with_package(
    executable: &Path,
    target_version: &str,
    behavior: UpgradeBehavior,
    prepared_package: Option<&Path>,
) -> Result<(), BifrostError> {
    // Capture the verified restarted owner once. If it exits after this point,
    // its explicit CLI handoff must still prevent Desktop from taking over.
    let runtime = behavior
        .expected_cli_port
        .map(live_cli_runtime_for_handoff)
        .transpose()?;
    if !behavior.update_desktop_app {
        return Ok(());
    }
    let result = update_desktop_app_with_runtime_and_package(
        executable,
        target_version,
        runtime,
        prepared_package,
    );
    if behavior.require_desktop_app_update {
        result
    } else {
        report_desktop_app_update_best_effort(result);
        Ok(())
    }
}
