use super::*;

#[tauri::command]
pub(super) fn issue_desktop_upgrade_origin_token() -> Result<String, String> {
    bifrost_core::upgrade_progress::issue_desktop_upgrade_origin_token(&shared_bifrost_data_dir())
        .map_err(|error| format!("failed to issue desktop upgrade origin: {error}"))
}

pub(super) fn desktop_upgrade_relaunch_marker_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DESKTOP_UPGRADE_RELAUNCH_MARKER_FILE)
}

pub(super) fn desktop_pending_install_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DESKTOP_PENDING_INSTALL_FILE)
}

pub(super) fn current_time_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

pub(super) fn read_pending_desktop_install(
    data_dir: &Path,
) -> Result<Option<PendingDesktopInstall>, String> {
    let marker_path = desktop_pending_install_path(data_dir);
    let content = match fs::read_to_string(&marker_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "failed to read deferred desktop installer {}: {error}",
                marker_path.display()
            ))
        }
    };
    let pending: PendingDesktopInstall = serde_json::from_str(&content)
        .map_err(|error| format!("failed to parse deferred desktop installer: {error}"))?;
    if pending.schema_version != DESKTOP_PENDING_INSTALL_SCHEMA_VERSION {
        return Err(format!(
            "unsupported deferred desktop installer schema {}",
            pending.schema_version
        ));
    }
    let fresh = current_time_millis()
        .checked_sub(pending.created_at_ms)
        .map(|age_ms| age_ms <= DESKTOP_UPGRADE_RELAUNCH_STALE_AFTER_MS)
        .unwrap_or(true);
    if !fresh {
        return Err("deferred desktop installer marker is stale".to_string());
    }
    let package = Path::new(&pending.package_path);
    if !package.is_file() {
        return Err(format!(
            "deferred desktop installer is missing: {}",
            package.display()
        ));
    }
    let extension = package
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if !extension.eq_ignore_ascii_case("msi") && !extension.eq_ignore_ascii_case("exe") {
        return Err(format!(
            "unsupported deferred desktop installer type: {}",
            package.display()
        ));
    }
    if pending.target_version.trim().is_empty() {
        return Err("deferred desktop installer target version is empty".to_string());
    }
    Ok(Some(pending))
}

pub(super) fn is_upgrade_relaunch_marker_active(
    marker: &DesktopUpgradeRelaunchMarker,
    now_ms: u64,
) -> bool {
    if marker.schema_version != DESKTOP_UPGRADE_RELAUNCH_SCHEMA_VERSION || marker.proxy_port == 0 {
        return false;
    }

    now_ms
        .checked_sub(marker.created_at_ms)
        .map(|age_ms| age_ms <= DESKTOP_UPGRADE_RELAUNCH_STALE_AFTER_MS)
        .unwrap_or(true)
}

pub(super) fn deferred_desktop_install_version_error(
    marker: &DesktopUpgradeRelaunchMarker,
    current_version: &str,
) -> Option<String> {
    let pending = marker.pending_install.as_ref()?;
    let expected = pending.target_version.trim().trim_start_matches('v');
    let installed = current_version.trim().trim_start_matches('v');
    (installed != expected).then(|| {
        format!(
            "deferred desktop installer target mismatch: expected v{expected}, relaunched v{installed}"
        )
    })
}

#[derive(Debug, Deserialize)]
pub(super) struct BackendSystemIdentity {
    pub(super) version: String,
    pub(super) pid: u32,
    #[serde(default)]
    pub(super) data_dir_fingerprint: Option<String>,
}

pub(super) fn probe_backend_identity(port: u16) -> Option<BackendSystemIdentity> {
    let client = direct_blocking_reqwest_client_builder()
        .timeout(Duration::from_millis(450))
        .build()
        .ok()?;
    let url = format!("http://{BACKEND_ADMIN_HOST}:{port}/_bifrost/api/system");
    let response = client.get(url).send().ok()?.error_for_status().ok()?;
    response.json().ok()
}

pub(super) fn external_cli_backend_matches_handoff(
    marker: &DesktopUpgradeRelaunchMarker,
    identity: &BackendSystemIdentity,
) -> bool {
    let version_matches = marker.target_version.as_deref().is_none_or(|target| {
        identity.version.trim().trim_start_matches('v') == target.trim().trim_start_matches('v')
    });
    let process_restarted = marker
        .observed_external_core_pid
        .is_none_or(|old_pid| identity.pid != old_pid);
    version_matches && (process_restarted || marker.target_version.is_some())
}

pub(super) fn backend_identity_matches_data_dir(
    identity: &BackendSystemIdentity,
    data_dir: &Path,
) -> bool {
    identity.data_dir_fingerprint.as_deref()
        == Some(bifrost_storage::data_dir_fingerprint_for(data_dir).as_str())
}

pub(super) fn wait_for_external_cli_backend(
    data_dir: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if probe_backend_identity(marker.proxy_port)
            .as_ref()
            .is_some_and(|identity| {
                backend_identity_matches_data_dir(identity, data_dir)
                    && external_cli_backend_matches_handoff(marker, identity)
            })
        {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

pub(super) enum ExternalCliBackendHandoff {
    Reuse(u16),
}

pub(super) fn failed_cli_handoff_can_retry_immediately(
    marker: &DesktopUpgradeRelaunchMarker,
    progress: &UpgradeProgress,
) -> bool {
    let target_matches = marker.target_version.as_deref().is_none_or(|target| {
        progress
            .target_version
            .as_deref()
            .is_some_and(|progress_target| {
                target.trim().trim_start_matches('v')
                    == progress_target.trim().trim_start_matches('v')
            })
    });
    progress.phase == UpgradePhase::Failed
        && target_matches
        && progress
            .error
            .as_deref()
            .is_some_and(|error| error.contains("CLI-owned backend did not restart"))
}

pub(super) fn external_cli_handoff_wait(
    data_dir: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
    normal_wait: Duration,
) -> Duration {
    if failed_cli_handoff_can_retry_immediately(marker, &read_progress(data_dir)) {
        Duration::ZERO
    } else {
        normal_wait
    }
}

pub(super) fn resolve_external_cli_backend_handoff(
    data_dir: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
    timeout: Duration,
) -> tauri::Result<ExternalCliBackendHandoff> {
    append_desktop_bootstrap_log(
        data_dir,
        format!(
            "desktop upgrade handoff is waiting for the CLI-owned backend; old_external_pid={:?} proxy_port={} target_version={:?}",
            marker.observed_external_core_pid, marker.proxy_port, marker.target_version
        ),
    );
    if wait_for_external_cli_backend(data_dir, marker, timeout) {
        append_desktop_bootstrap_log(
            data_dir,
            format!(
                "reusing restarted CLI-owned backend on port {}",
                marker.proxy_port
            ),
        );
        return Ok(ExternalCliBackendHandoff::Reuse(marker.proxy_port));
    }
    Err(anyhow(format!(
        "CLI-owned backend did not restart on port {} with target version {:?}; refusing to launch a desktop-managed core. Retry the CLI upgrade, restart the CLI service on its original port, or click Start Bifrost Service once the port is free to launch a desktop-managed core.",
        marker.proxy_port, marker.target_version
    )))
}

pub(super) fn upgrade_relaunch_uses_external_cli_backend(
    marker: &DesktopUpgradeRelaunchMarker,
) -> bool {
    marker.old_core_pid.is_none()
}

pub(super) fn resolve_upgrade_relaunch_backend_pids(
    data_dir: &Path,
    proxy_port: u16,
    managed_child_pid: Option<u32>,
    identity: Option<&BackendSystemIdentity>,
) -> (Option<u32>, Option<u32>) {
    if let Some(child_pid) = managed_child_pid {
        return (Some(child_pid), None);
    }

    let runtime = read_desktop_runtime_marker(data_dir);
    if let Some(identity) = identity {
        let owned_by_desktop = runtime.as_ref().is_some_and(|marker| {
            marker.start_mode.as_deref() == Some("desktop")
                && runtime_marker_matches_active_backend(marker, proxy_port, identity)
        });
        if owned_by_desktop {
            return (Some(identity.pid), None);
        }
        return (None, Some(identity.pid));
    }

    if let Some(marker) = runtime.as_ref() {
        if marker.start_mode.as_deref() != Some("desktop")
            && marker.port == proxy_port
            && process_is_running(marker.pid)
        {
            return (None, Some(marker.pid));
        }
    }

    (Some(0), None)
}

pub(super) fn manual_start_can_clear_cli_handoff(
    data_dir: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
) -> bool {
    if !upgrade_relaunch_uses_external_cli_backend(marker) {
        return false;
    }
    if wait_for_external_cli_backend(data_dir, marker, Duration::ZERO) {
        return false;
    }
    if !is_port_available(marker.proxy_port) {
        return false;
    }
    let live_cli_runtime = read_desktop_runtime_marker(data_dir).is_some_and(|runtime| {
        runtime.start_mode.as_deref() != Some("desktop")
            && runtime.port == marker.proxy_port
            && process_is_running(runtime.pid)
    });
    !live_cli_runtime
}

pub(super) fn write_upgrade_relaunch_marker(
    data_dir: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
) -> tauri::Result<PathBuf> {
    fs::create_dir_all(data_dir)
        .map_err(|error| anyhow(format!("failed to create desktop data dir: {error}")))?;
    let marker_path = desktop_upgrade_relaunch_marker_path(data_dir);
    let content = serde_json::to_string_pretty(marker)
        .map_err(|error| anyhow(format!("failed to encode upgrade relaunch marker: {error}")))?;
    fs::write(&marker_path, format!("{content}\n"))
        .map_err(|error| anyhow(format!("failed to write upgrade relaunch marker: {error}")))?;
    Ok(marker_path)
}

pub(super) fn read_active_upgrade_relaunch_marker(
    data_dir: &Path,
) -> Option<DesktopUpgradeRelaunchMarker> {
    let marker_path = desktop_upgrade_relaunch_marker_path(data_dir);
    let content = match fs::read_to_string(&marker_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            append_desktop_bootstrap_log(
                data_dir,
                format!("failed to read desktop upgrade relaunch marker: {error}"),
            );
            return None;
        }
    };

    let marker = match serde_json::from_str::<DesktopUpgradeRelaunchMarker>(&content) {
        Ok(marker) => marker,
        Err(error) => {
            append_desktop_bootstrap_log(
                data_dir,
                format!("discarding invalid desktop upgrade relaunch marker: {error}"),
            );
            let _ = fs::remove_file(&marker_path);
            return None;
        }
    };

    if is_upgrade_relaunch_marker_active(&marker, current_time_millis()) {
        Some(marker)
    } else {
        append_desktop_bootstrap_log(data_dir, "discarding stale desktop upgrade relaunch marker");
        let _ = fs::remove_file(&marker_path);
        None
    }
}

pub(super) fn clear_upgrade_relaunch_marker(data_dir: &Path) {
    let marker_path = desktop_upgrade_relaunch_marker_path(data_dir);
    if let Err(error) = fs::remove_file(&marker_path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            append_desktop_bootstrap_log(
                data_dir,
                format!("failed to clear desktop upgrade relaunch marker: {error}"),
            );
        }
    }
}

pub(super) fn upgrade_relaunch_marker_matches_owner(
    marker_path: &Path,
    expected_old_app_pid: u32,
    expected_created_at_ms: Option<u64>,
) -> Option<bool> {
    let content = match fs::read_to_string(marker_path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    let Ok(marker) = serde_json::from_str::<DesktopUpgradeRelaunchMarker>(&content) else {
        return None;
    };
    let pid_matches = marker.old_app_pid == expected_old_app_pid;
    let timestamp_matches =
        expected_created_at_ms.is_none_or(|created_at_ms| marker.created_at_ms == created_at_ms);
    Some(pid_matches && timestamp_matches)
}

pub(super) fn clear_upgrade_relaunch_marker_if_owned(
    data_dir: &Path,
    expected_old_app_pid: u32,
    expected_created_at_ms: Option<u64>,
) -> bool {
    let marker_path = desktop_upgrade_relaunch_marker_path(data_dir);
    if upgrade_relaunch_marker_matches_owner(
        &marker_path,
        expected_old_app_pid,
        expected_created_at_ms,
    ) != Some(true)
    {
        return false;
    }
    clear_upgrade_relaunch_marker(data_dir);
    true
}

pub(super) fn abort_cancelled_upgrade_relaunch(state: &BackendState, shutdown_error: &str) -> bool {
    let helper = state
        .upgrade_relaunch_helper
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let marker_cleared =
        clear_upgrade_relaunch_marker_if_owned(&state.data_dir, std::process::id(), None);
    if helper.is_none() && !marker_cleared {
        return false;
    }

    if let Some(child) = helper {
        let helper_pid = child.id();
        match terminate_child(child) {
            Ok(()) => append_desktop_bootstrap_log(
                &state.data_dir,
                format!(
                    "terminated cancelled desktop upgrade relaunch helper pid={helper_pid}"
                ),
            ),
            Err(error) => append_desktop_bootstrap_log(
                &state.data_dir,
                format!(
                    "failed to terminate cancelled desktop upgrade relaunch helper pid={helper_pid}: {error}"
                ),
            ),
        }
    }

    let _ = persist_desktop_upgrade_handoff_failure(
        &state.data_dir,
        format!("Desktop shutdown cancelled before restart handoff: {shutdown_error}"),
    );
    true
}

pub(super) fn resolve_desktop_upgrade_terminal_target_version(
    explicit_target: Option<&str>,
    previous: &UpgradeProgress,
    phase: UpgradePhase,
    current_app_version: &str,
) -> Option<String> {
    let normalize = |raw: &str| {
        let trimmed = raw.trim().trim_start_matches('v');
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    if let Some(target) = explicit_target.and_then(normalize) {
        return Some(target);
    }
    if previous.is_active() {
        if let Some(prev_target) = previous.target_version.as_deref().and_then(normalize) {
            return Some(prev_target);
        }
    }
    match phase {
        UpgradePhase::Completed => normalize(current_app_version),
        _ => previous.target_version.as_deref().and_then(normalize),
    }
}

#[cfg(test)]
pub(super) fn write_desktop_upgrade_terminal_progress(
    data_dir: &Path,
    phase: UpgradePhase,
    message: &str,
    error: Option<String>,
) {
    write_desktop_upgrade_terminal_progress_with_target(data_dir, phase, message, None, error);
}

pub(super) fn write_desktop_upgrade_terminal_progress_with_target(
    data_dir: &Path,
    phase: UpgradePhase,
    message: &str,
    explicit_target: Option<&str>,
    error: Option<String>,
) {
    let previous = read_progress(data_dir);
    let target_version = resolve_desktop_upgrade_terminal_target_version(
        explicit_target,
        &previous,
        phase,
        env!("CARGO_PKG_VERSION"),
    );
    let progress = UpgradeProgress::new(phase, message)
        .with_target(target_version)
        .with_source(Some(
            previous.source.unwrap_or_else(|| "desktop".to_string()),
        ))
        .with_error(error);
    write_progress(data_dir, &progress);
}

pub(super) fn persist_desktop_upgrade_handoff_failure(data_dir: &Path, message: String) -> String {
    persist_desktop_upgrade_handoff_failure_with_target(data_dir, None, message)
}

pub(super) fn persist_desktop_upgrade_handoff_failure_with_target(
    data_dir: &Path,
    explicit_target: Option<&str>,
    message: String,
) -> String {
    append_desktop_bootstrap_log(
        data_dir,
        format!("desktop upgrade restart handoff failed: {message}"),
    );
    write_desktop_upgrade_terminal_progress_with_target(
        data_dir,
        UpgradePhase::Failed,
        "Desktop restart handoff failed",
        explicit_target,
        Some(message.clone()),
    );
    message
}

pub(super) fn upgrade_handoff_requires_backend_release(
    marker: &DesktopUpgradeRelaunchMarker,
) -> bool {
    marker.old_core_pid.is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UpgradeHandoffReleaseState {
    pub(super) marker_cancelled: bool,
    pub(super) app_exited: bool,
    pub(super) core_exited: Option<bool>,
    pub(super) port_released: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum UpgradeRelaunchHelperDecision {
    LaunchTarget,
    Cancelled,
    Fail(String),
}

pub(super) fn decide_upgrade_relaunch_helper_action(
    marker: &DesktopUpgradeRelaunchMarker,
    state: UpgradeHandoffReleaseState,
) -> UpgradeRelaunchHelperDecision {
    if state.marker_cancelled {
        return UpgradeRelaunchHelperDecision::Cancelled;
    }
    if !state.app_exited {
        return UpgradeRelaunchHelperDecision::Fail(format!(
            "Old Desktop process (PID {}) did not exit before restart handoff.",
            marker.old_app_pid
        ));
    }
    if upgrade_handoff_requires_backend_release(marker) {
        if state.core_exited == Some(false) {
            return UpgradeRelaunchHelperDecision::Fail(format!(
                "Old Bifrost core process (PID {}) did not exit before restart handoff.",
                marker.old_core_pid.unwrap_or_default()
            ));
        }
        if state.port_released == Some(false) {
            return UpgradeRelaunchHelperDecision::Fail(format!(
                "Proxy port {} was still occupied before restart handoff.",
                marker.proxy_port
            ));
        }
    }
    UpgradeRelaunchHelperDecision::LaunchTarget
}

pub(super) fn wait_for_upgrade_handoff_release(
    data_dir: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
) {
    let _ = wait_for_upgrade_handoff_release_with(data_dir, marker, None);
}

pub(super) fn wait_for_upgrade_handoff_release_for_helper(
    data_dir: &Path,
    marker_path: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
) -> UpgradeHandoffReleaseState {
    wait_for_upgrade_handoff_release_with(data_dir, marker, Some(marker_path))
}

fn wait_for_upgrade_handoff_release_with(
    data_dir: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
    cancel_marker_path: Option<&Path>,
) -> UpgradeHandoffReleaseState {
    append_desktop_bootstrap_log(
        data_dir,
        format!(
            "waiting for desktop upgrade handoff release; old_app_pid={} old_core_pid={:?} proxy_port={}",
            marker.old_app_pid, marker.old_core_pid, marker.proxy_port
        ),
    );
    let is_cancelled = || {
        cancel_marker_path.is_some_and(|path| {
            upgrade_relaunch_marker_matches_owner(
                path,
                marker.old_app_pid,
                Some(marker.created_at_ms),
            ) == Some(false)
        })
    };
    let (app_exited, app_cancelled) = wait_for_process_exit_until(
        marker.old_app_pid,
        DESKTOP_UPGRADE_RELAUNCH_PROCESS_WAIT,
        is_cancelled,
    );
    if app_cancelled {
        return UpgradeHandoffReleaseState {
            marker_cancelled: true,
            app_exited: false,
            core_exited: None,
            port_released: None,
        };
    }
    if cancel_marker_path.is_some() && !app_exited {
        append_desktop_bootstrap_log(
            data_dir,
            format!(
                "desktop upgrade process wait complete; app_exited=false core_exited={}",
                if marker.old_core_pid.is_some() {
                    "skipped"
                } else {
                    "unknown"
                }
            ),
        );
        return UpgradeHandoffReleaseState {
            marker_cancelled: false,
            app_exited: false,
            core_exited: marker.old_core_pid.map(|_| false),
            port_released: upgrade_handoff_requires_backend_release(marker).then_some(false),
        };
    }

    let core_exited = if let Some(old_core_pid) = marker.old_core_pid {
        let (exited, core_cancelled) = wait_for_process_exit_until(
            old_core_pid,
            DESKTOP_UPGRADE_RELAUNCH_PROCESS_WAIT,
            is_cancelled,
        );
        if core_cancelled {
            return UpgradeHandoffReleaseState {
                marker_cancelled: true,
                app_exited,
                core_exited: Some(false),
                port_released: None,
            };
        }
        append_desktop_bootstrap_log(
            data_dir,
            format!(
                "desktop upgrade process wait complete; app_exited={} core_exited={}",
                app_exited, exited
            ),
        );
        Some(exited)
    } else {
        append_desktop_bootstrap_log(
            data_dir,
            format!(
                "desktop upgrade process wait complete; app_exited={} core_exited=unknown",
                app_exited
            ),
        );
        None
    };

    let port_released = if upgrade_handoff_requires_backend_release(marker) {
        if cancel_marker_path.is_some() && core_exited == Some(false) {
            Some(false)
        } else {
            let (released, port_cancelled) = wait_for_backend_shutdown_until(
                marker.proxy_port,
                DESKTOP_UPGRADE_RELAUNCH_PORT_WAIT,
                is_cancelled,
            );
            if port_cancelled {
                return UpgradeHandoffReleaseState {
                    marker_cancelled: true,
                    app_exited,
                    core_exited,
                    port_released: Some(false),
                };
            }
            append_desktop_bootstrap_log(
                data_dir,
                format!(
                    "desktop upgrade port wait complete; proxy_port={} released={}",
                    marker.proxy_port, released
                ),
            );
            Some(released)
        }
    } else {
        append_desktop_bootstrap_log(
            data_dir,
            format!(
                "desktop upgrade preserves CLI-owned backend on port {}; skipping backend release wait",
                marker.proxy_port
            ),
        );
        None
    };

    UpgradeHandoffReleaseState {
        marker_cancelled: false,
        app_exited,
        core_exited,
        port_released,
    }
}

pub(super) fn run_desktop_upgrade_relaunch_helper_from_env() -> bool {
    if !env_flag_enabled(DESKTOP_UPGRADE_RELAUNCH_HELPER_ENV) {
        return false;
    }

    let marker_path = match std::env::var_os(DESKTOP_UPGRADE_RELAUNCH_MARKER_ENV) {
        Some(path) => PathBuf::from(path),
        None => return true,
    };
    let target = match std::env::var_os(DESKTOP_UPGRADE_RELAUNCH_TARGET_ENV) {
        Some(target) => PathBuf::from(target),
        None => return true,
    };
    let data_dir = marker_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    let marker = match fs::read_to_string(&marker_path)
        .ok()
        .and_then(|content| serde_json::from_str::<DesktopUpgradeRelaunchMarker>(&content).ok())
    {
        Some(marker) => marker,
        None => return true,
    };

    append_desktop_bootstrap_log(
        &data_dir,
        format!(
            "desktop upgrade relaunch helper started; old_app_pid={} old_core_pid={:?} proxy_port={} target={}",
            marker.old_app_pid,
            marker.old_core_pid,
            marker.proxy_port,
            target.display()
        ),
    );
    let release_state =
        wait_for_upgrade_handoff_release_for_helper(&data_dir, &marker_path, &marker);
    match decide_upgrade_relaunch_helper_action(&marker, release_state) {
        UpgradeRelaunchHelperDecision::Cancelled => {
            append_desktop_bootstrap_log(
                &data_dir,
                "desktop upgrade relaunch helper cancelled because handoff marker was cleared",
            );
            return true;
        }
        UpgradeRelaunchHelperDecision::Fail(reason) => {
            clear_upgrade_relaunch_marker_if_owned(
                &data_dir,
                marker.old_app_pid,
                Some(marker.created_at_ms),
            );
            let _ = persist_desktop_upgrade_handoff_failure_with_target(
                &data_dir,
                marker.target_version.as_deref(),
                reason,
            );
            return true;
        }
        UpgradeRelaunchHelperDecision::LaunchTarget => {}
    }

    let mut command = relaunch_command_for_target(&target);
    sanitize_desktop_upgrade_relaunch_command(&mut command);
    hide_windows_child_console(&mut command);
    match command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => append_desktop_bootstrap_log(
            &data_dir,
            format!(
                "desktop upgrade relaunch helper opened target; pid={}",
                child.id()
            ),
        ),
        Err(error) => {
            let message = format!("desktop upgrade relaunch helper failed to open target: {error}");
            append_desktop_bootstrap_log(&data_dir, &message);
            write_desktop_upgrade_terminal_progress_with_target(
                &data_dir,
                UpgradePhase::Failed,
                "Desktop app restart failed",
                marker.target_version.as_deref(),
                Some(message),
            );
        }
    }

    true
}

pub(super) fn relaunch_command_for_target(target: &Path) -> Command {
    #[cfg(target_os = "macos")]
    {
        if target.extension().and_then(|extension| extension.to_str()) == Some("app") {
            let mut command = Command::new("open");
            command.arg("-n").arg(target);
            return command;
        }
    }

    Command::new(target)
}

pub(super) fn sanitize_desktop_upgrade_relaunch_command(command: &mut Command) {
    command
        .env_remove(DESKTOP_UPGRADE_RELAUNCH_HELPER_ENV)
        .env_remove(DESKTOP_UPGRADE_RELAUNCH_MARKER_ENV)
        .env_remove(DESKTOP_UPGRADE_RELAUNCH_TARGET_ENV)
        .env_remove(EXTERNAL_CLI_WORKER_ENV)
        .env_remove(bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV)
        .env_remove(bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV)
        .env_remove("BIFROST_PARENT_UPGRADE_LOCK_TOKEN_INTERNAL")
        .env_remove("BIFROST_PARENT_UPGRADE_LOCK_OWNER_PID_INTERNAL");
}

pub(super) fn wait_for_process_exit_until(
    pid: u32,
    timeout: Duration,
    mut cancelled: impl FnMut() -> bool,
) -> (bool, bool) {
    if pid == 0 {
        return (true, false);
    }

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cancelled() {
            return (false, true);
        }
        if !process_is_running(pid) {
            return (true, false);
        }

        std::thread::sleep(Duration::from_millis(150));
    }

    if cancelled() {
        (false, true)
    } else {
        (!process_is_running(pid), false)
    }
}

pub(super) fn wait_for_backend_shutdown_until(
    port: u16,
    timeout: Duration,
    mut cancelled: impl FnMut() -> bool,
) -> (bool, bool) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cancelled() {
            return (false, true);
        }
        if !probe_backend_health(port) {
            return (true, false);
        }

        std::thread::sleep(Duration::from_millis(150));
    }

    if cancelled() {
        (false, true)
    } else {
        (!probe_backend_health(port), false)
    }
}

pub(super) fn process_is_running(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }

    #[cfg(unix)]
    {
        Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    #[cfg(windows)]
    {
        let filter = format!("PID eq {pid}");
        Command::new("tasklist")
            .args(["/FI", &filter, "/NH"])
            .stdin(Stdio::null())
            .output()
            .map(|output| {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
            })
            .unwrap_or(false)
    }

    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

#[tauri::command]
pub(super) fn restart_desktop_after_update(app: AppHandle) -> Result<(), String> {
    let state = app
        .try_state::<BackendState>()
        .ok_or_else(|| "desktop backend state is not available".to_string())?;
    if state.shutdown_started.load(Ordering::SeqCst) {
        return Err("desktop shutdown is already in progress".to_string());
    }
    let exe = std::env::current_exe().map_err(|error| {
        persist_desktop_upgrade_handoff_failure(
            &state.data_dir,
            format!("failed to resolve current desktop executable: {error}"),
        )
    })?;

    let managed_child_pid = state
        .child
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().map(|child| child.id()));
    let proxy_port = state
        .port
        .lock()
        .map(|guard| *guard)
        .unwrap_or(DEFAULT_BACKEND_PORT);
    let observed_identity = managed_child_pid
        .is_none()
        .then(|| probe_backend_identity(proxy_port))
        .flatten();
    let (old_core_pid, observed_external_core_pid) = resolve_upgrade_relaunch_backend_pids(
        &state.data_dir,
        proxy_port,
        managed_child_pid,
        observed_identity.as_ref(),
    );
    let pending_install = read_pending_desktop_install(&state.data_dir).map_err(|error| {
        persist_desktop_upgrade_handoff_failure(
            &state.data_dir,
            format!("failed to prepare deferred desktop install: {error}"),
        )
    })?;
    let previous_progress = read_progress(&state.data_dir);
    let target_version = pending_install
        .as_ref()
        .map(|pending| pending.target_version.clone())
        .or_else(|| {
            previous_progress
                .is_active()
                .then_some(previous_progress.target_version)
                .flatten()
        });
    let app_target = desktop_relaunch_target(&exe);
    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: DESKTOP_UPGRADE_RELAUNCH_SCHEMA_VERSION,
        created_at_ms: current_time_millis(),
        old_app_pid: std::process::id(),
        old_core_pid,
        observed_external_core_pid,
        proxy_port,
        app_target: app_target.to_string_lossy().into_owned(),
        target_version,
        pending_install,
        rollback: None,
    };
    let marker_path = write_upgrade_relaunch_marker(&state.data_dir, &marker).map_err(|error| {
        persist_desktop_upgrade_handoff_failure(
            &state.data_dir,
            format!("failed to prepare desktop upgrade relaunch: {error}"),
        )
    })?;
    append_desktop_bootstrap_log(
        &state.data_dir,
        format!(
            "desktop upgrade relaunch marker written; old_app_pid={} old_core_pid={:?} observed_external_core_pid={:?} proxy_port={} target={} target_version={:?} deferred_install={}",
            marker.old_app_pid,
            marker.old_core_pid,
            marker.observed_external_core_pid,
            marker.proxy_port,
            marker.app_target,
            marker.target_version,
            marker.pending_install.is_some()
        ),
    );
    let helper = spawn_desktop_upgrade_relaunch_helper(&exe, &marker_path, &app_target, &marker)
        .map_err(|error| {
            clear_upgrade_relaunch_marker(&state.data_dir);
            persist_desktop_upgrade_handoff_failure(
                &state.data_dir,
                format!("failed to spawn desktop upgrade relaunch helper: {error}"),
            )
        })?;
    let helper_pid = helper.id();
    if let Ok(mut guard) = state.upgrade_relaunch_helper.lock() {
        *guard = Some(helper);
    }
    append_desktop_bootstrap_log(
        &state.data_dir,
        format!(
            "desktop upgrade relaunch helper spawned; pid={helper_pid} target={}",
            marker.app_target
        ),
    );
    app.exit(0);
    Ok(())
}

pub(super) fn desktop_relaunch_target(exe: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(app_bundle) = macos_app_bundle_from_exe_path(exe) {
            return app_bundle;
        }
    }

    exe.to_path_buf()
}

pub(super) fn spawn_desktop_upgrade_relaunch_helper(
    exe: &Path,
    marker_path: &Path,
    target: &Path,
    marker: &DesktopUpgradeRelaunchMarker,
) -> tauri::Result<Child> {
    #[cfg(target_os = "windows")]
    if marker.pending_install.is_some() {
        return spawn_windows_desktop_upgrade_handoff(marker_path, target);
    }

    #[cfg(not(target_os = "windows"))]
    let _ = marker;
    let mut command = Command::new(exe);
    command
        .env(DESKTOP_UPGRADE_RELAUNCH_HELPER_ENV, "1")
        .env(DESKTOP_UPGRADE_RELAUNCH_MARKER_ENV, marker_path)
        .env(DESKTOP_UPGRADE_RELAUNCH_TARGET_ENV, target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_windows_child_console(&mut command);
    command
        .spawn()
        .map_err(|error| anyhow(format!("failed to spawn relaunch helper: {error}")))
}

#[cfg(target_os = "windows")]
pub(super) fn spawn_windows_desktop_upgrade_handoff(
    marker_path: &Path,
    target: &Path,
) -> tauri::Result<Child> {
    let data_dir = marker_path
        .parent()
        .ok_or_else(|| anyhow("desktop upgrade marker has no parent directory".to_string()))?;
    let script_path = data_dir.join(format!(
        ".desktop-upgrade-handoff-{}.ps1",
        std::process::id()
    ));
    fs::write(&script_path, WINDOWS_DESKTOP_UPGRADE_HANDOFF_SCRIPT)
        .map_err(|error| anyhow(format!("failed to write Windows upgrade handoff: {error}")))?;
    let mut command = windows_desktop_upgrade_handoff_command(&script_path, marker_path, target);
    hide_windows_child_console(&mut command);
    let result = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| anyhow(format!("failed to spawn Windows upgrade handoff: {error}")));
    if result.is_err() {
        let _ = fs::remove_file(script_path);
    }
    result
}

#[cfg(any(target_os = "windows", test))]
pub(super) const WINDOWS_DESKTOP_UPGRADE_HANDOFF_SCRIPT: &str = r#"
param([string]$MarkerPath, [string]$TargetPath)
$ErrorActionPreference = "Stop"
$dataDir = Split-Path -Parent $MarkerPath
$progressPath = Join-Path $dataDir "upgrade-progress.json"
$pendingPath = Join-Path $dataDir "desktop-upgrade-pending-install.json"
$bootstrapLog = Join-Path $dataDir "logs\desktop-bootstrap.log"

function Write-BootstrapLog([string]$Message) {
  $logDir = Split-Path -Parent $bootstrapLog
  New-Item -ItemType Directory -Path $logDir -Force | Out-Null
  Add-Content -LiteralPath $bootstrapLog -Value "$(Get-Date -Format o) $Message" -Encoding UTF8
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

function Write-Progress([string]$Phase, [string]$Message, [string]$TargetVersion, [string]$ErrorMessage) {
  $payload = [ordered]@{
    phase = $Phase
    percent = $null
    message = $Message
    target_version = $TargetVersion
    source = "desktop"
    error = if ($ErrorMessage) { $ErrorMessage } else { $null }
    updated_at = (Get-Date).ToUniversalTime().ToString("o")
  }
  $tmpPath = "$progressPath.tmp.$PID.$([Guid]::NewGuid().ToString('N'))"
  try {
    $json = $payload | ConvertTo-Json -Compress
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($tmpPath, $json, $utf8NoBom)
    for ($attempt = 0; $attempt -lt 100; $attempt++) {
      try {
        Move-Item -LiteralPath $tmpPath -Destination $progressPath -Force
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
}

function Wait-ForProcessExit([uint32]$ProcessId, [string]$Label) {
  if ($ProcessId -eq 0) { return }
  $deadline = [DateTime]::UtcNow.AddSeconds(30)
  while ([DateTime]::UtcNow -lt $deadline) {
    if (-not (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) { return }
    Start-Sleep -Milliseconds 200
  }
  throw "$Label process $ProcessId did not exit within 30 seconds"
}

function Write-Marker($Marker) {
  $tmpPath = "$MarkerPath.tmp.$PID.$([Guid]::NewGuid().ToString('N'))"
  try {
    $json = $Marker | ConvertTo-Json -Depth 8
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($tmpPath, $json, $utf8NoBom)
    for ($attempt = 0; $attempt -lt 100; $attempt++) {
      try {
        Move-Item -LiteralPath $tmpPath -Destination $MarkerPath -Force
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
}

function New-InstallSnapshot($Marker) {
  $installDir = Split-Path -Parent $TargetPath
  if (-not $installDir) { throw "desktop app target has no install directory: $TargetPath" }
  $installParent = Split-Path -Parent $installDir
  if (-not $installParent) { throw "desktop app install directory has no parent: $installDir" }
  $backupDir = Join-Path $installParent (".Bifrost.rollback-" + [Guid]::NewGuid().ToString("N"))
  $hadPreviousInstall = Test-Path -LiteralPath $installDir -PathType Container
  New-Item -ItemType Directory -Path $backupDir -Force | Out-Null
  try {
    if ($hadPreviousInstall) {
      Get-ChildItem -LiteralPath $installDir -Force | Copy-Item -Destination $backupDir -Recurse -Force
    }
    $rollback = [ordered]@{
      install_dir = $installDir
      backup_dir = $backupDir
      had_previous_install = $hadPreviousInstall
    }
    $Marker | Add-Member -NotePropertyName rollback -NotePropertyValue $rollback -Force
    Write-Marker $Marker
  } catch {
    Remove-Item -LiteralPath $backupDir -Recurse -Force -ErrorAction SilentlyContinue
    throw
  }
  Write-BootstrapLog "deferred desktop install snapshot created; install_dir=$installDir backup_dir=$backupDir had_previous_install=$hadPreviousInstall"
  return $rollback
}

function Remove-InstallSnapshot($Rollback) {
  if ($null -ne $Rollback -and $Rollback.backup_dir) {
    Remove-Item -LiteralPath ([string]$Rollback.backup_dir) -Recurse -Force -ErrorAction SilentlyContinue
  }
}

function Stop-InstallDirectoryProcesses([string]$InstallDir) {
  try {
    $prefix = [System.IO.Path]::GetFullPath($InstallDir).TrimEnd('\') + '\'
    Get-CimInstance Win32_Process -ErrorAction SilentlyContinue | Where-Object {
      $_.ExecutablePath -and [System.IO.Path]::GetFullPath([string]$_.ExecutablePath).StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)
    } | ForEach-Object {
      Stop-Process -Id ([uint32]$_.ProcessId) -Force -ErrorAction SilentlyContinue
    }
  } catch {}
}

function Restore-InstallSnapshot($Rollback) {
  if ($null -eq $Rollback) { throw "desktop install rollback metadata is missing" }
  $installDir = [string]$Rollback.install_dir
  $backupDir = [string]$Rollback.backup_dir
  $hadPreviousInstall = [bool]$Rollback.had_previous_install
  if ($hadPreviousInstall -and -not (Test-Path -LiteralPath $backupDir -PathType Container)) {
    throw "desktop install rollback snapshot is missing: $backupDir"
  }
  Stop-InstallDirectoryProcesses $installDir
  $failedDir = "$installDir.failed-upgrade-$PID"
  Remove-Item -LiteralPath $failedDir -Recurse -Force -ErrorAction SilentlyContinue
  $deadline = [DateTime]::UtcNow.AddSeconds(30)
  while (Test-Path -LiteralPath $installDir) {
    try {
      Move-Item -LiteralPath $installDir -Destination $failedDir -Force
      break
    } catch {
      if ([DateTime]::UtcNow -ge $deadline) { throw }
      Stop-InstallDirectoryProcesses $installDir
      Start-Sleep -Milliseconds 250
    }
  }
  try {
    if ($hadPreviousInstall) {
      New-Item -ItemType Directory -Path $installDir -Force | Out-Null
      Get-ChildItem -LiteralPath $backupDir -Force | Copy-Item -Destination $installDir -Recurse -Force
    }
  } catch {
    Remove-Item -LiteralPath $installDir -Recurse -Force -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $failedDir) {
      Move-Item -LiteralPath $failedDir -Destination $installDir -Force -ErrorAction SilentlyContinue
    }
    throw
  }
  Remove-Item -LiteralPath $failedDir -Recurse -Force -ErrorAction SilentlyContinue
  Remove-InstallSnapshot $Rollback
  Write-BootstrapLog "previous desktop install restored; install_dir=$installDir"
}

function Read-TerminalProgress() {
  if (-not (Test-Path -LiteralPath $progressPath -PathType Leaf)) { return $null }
  try {
    $progress = Read-JsonWithRetry $progressPath
    if ($progress.phase -in @("completed", "failed")) { return $progress }
  } catch {}
  return $null
}

function Wait-ForDesktopVerification($StartedApp) {
  $deadline = [DateTime]::UtcNow.AddMinutes(2)
  while ([DateTime]::UtcNow -lt $deadline) {
    $terminal = Read-TerminalProgress
    if ($null -ne $terminal) { return $terminal }
    if ($StartedApp.HasExited) {
      return [pscustomobject]@{
        phase = "failed"
        error = "restarted desktop app exited before completing version and core verification"
      }
    }
    Start-Sleep -Milliseconds 250
    $StartedApp.Refresh()
  }
  return [pscustomobject]@{
    phase = "failed"
    error = "restarted desktop app did not complete version and core verification within 120 seconds"
  }
}

$targetVersion = $null
$packagePath = $null
$rollback = $null
try {
  $marker = Read-JsonWithRetry $MarkerPath
  if ($marker.pending_install) { $targetVersion = [string]$marker.pending_install.target_version }
  Wait-ForProcessExit ([uint32]$marker.old_app_pid) "desktop app"
  if ($null -ne $marker.old_core_pid) {
    Wait-ForProcessExit ([uint32]$marker.old_core_pid) "desktop core"
  }

  if ($marker.pending_install) {
    $packagePath = [string]$marker.pending_install.package_path
    if (-not (Test-Path -LiteralPath $packagePath -PathType Leaf)) {
      throw "deferred desktop installer is missing: $packagePath"
    }
    $rollback = New-InstallSnapshot $marker
    Write-Progress "installing" "Installing desktop app after shutdown..." $targetVersion $null
    Write-BootstrapLog "starting deferred desktop installer; target_version=$targetVersion package=$packagePath"
    $extension = [System.IO.Path]::GetExtension($packagePath).ToLowerInvariant()
    if ($extension -eq ".msi") {
      $installerLog = Join-Path $dataDir "logs\desktop-upgrade-installer.log"
      $quotedPackagePath = '"' + $packagePath + '"'
      $quotedInstallerLog = '"' + $installerLog + '"'
      $installerArgs = @("/i", $quotedPackagePath, "/qn", "/norestart", "ALLUSERS=2", "MSIINSTALLPERUSER=1", "/l*v", $quotedInstallerLog)
      $installer = Start-Process -FilePath "msiexec.exe" -ArgumentList $installerArgs -PassThru
    } elseif ($extension -eq ".exe") {
      $installer = Start-Process -FilePath $packagePath -ArgumentList @("/S") -PassThru
    } else {
      throw "unsupported deferred desktop installer type: $packagePath"
    }

    $deadline = [DateTime]::UtcNow.AddMinutes(10)
    while (-not $installer.WaitForExit(30000)) {
      if ([DateTime]::UtcNow -ge $deadline) {
        try { $installer.Kill() } catch {}
        throw "desktop installer timed out after 600 seconds"
      }
      Write-Progress "installing" "Installing desktop app after shutdown..." $targetVersion $null
    }
    if ($installer.ExitCode -notin @(0, 1641, 3010)) {
      throw "desktop installer exited with code $($installer.ExitCode)"
    }
    Write-BootstrapLog "deferred desktop installer completed; target_version=$targetVersion"
  }

  $startedApp = Start-Process -FilePath $TargetPath -PassThru
  Write-BootstrapLog "desktop upgrade handoff opened target: $TargetPath"
  if ($null -ne $rollback) {
    $terminal = Wait-ForDesktopVerification $startedApp
    if ([string]$terminal.phase -ne "completed") {
      $failure = if ($terminal.error) { [string]$terminal.error } else { "restarted desktop app reported upgrade failure" }
      if (-not $startedApp.HasExited) {
        try { Wait-ForProcessExit ([uint32]$startedApp.Id) "replacement desktop app" } catch {
          Stop-Process -Id ([uint32]$startedApp.Id) -Force -ErrorAction SilentlyContinue
        }
      }
      Restore-InstallSnapshot $rollback
      Remove-Item -LiteralPath $MarkerPath -Force -ErrorAction SilentlyContinue
      Remove-Item -LiteralPath $pendingPath -Force -ErrorAction SilentlyContinue
      if ([bool]$marker.pending_install.package_owned_by_updater) {
        Remove-Item -LiteralPath $packagePath -Force -ErrorAction SilentlyContinue
      }
      $message = "$failure; previous desktop app restored"
      Write-Progress "failed" "Desktop app verification failed; previous version restored" $targetVersion $message
      Write-BootstrapLog $message
      Start-Process -FilePath $TargetPath | Out-Null
      Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
      exit 1
    }
    Remove-InstallSnapshot $rollback
    Remove-Item -LiteralPath $MarkerPath -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $pendingPath -Force -ErrorAction SilentlyContinue
    if ([bool]$marker.pending_install.package_owned_by_updater) {
      Remove-Item -LiteralPath $packagePath -Force -ErrorAction SilentlyContinue
    }
    Write-BootstrapLog "deferred desktop install transaction committed; target_version=$targetVersion"
  }
  Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
} catch {
  $message = "desktop upgrade handoff failed: $($_.Exception.Message)"
  if ($null -ne $rollback) {
    try {
      Restore-InstallSnapshot $rollback
      $message = "$message; previous desktop app restored"
    } catch {
      $message = "$message; failed to restore previous desktop app: $($_.Exception.Message)"
    }
  }
  Remove-Item -LiteralPath $MarkerPath -Force -ErrorAction SilentlyContinue
  Remove-Item -LiteralPath $pendingPath -Force -ErrorAction SilentlyContinue
  if ($null -ne $packagePath -and [bool]$marker.pending_install.package_owned_by_updater) {
    Remove-Item -LiteralPath $packagePath -Force -ErrorAction SilentlyContinue
  }
  Write-Progress "failed" "Desktop app install or restart failed" $targetVersion $message
  Write-BootstrapLog $message
  try { Start-Process -FilePath $TargetPath | Out-Null } catch {}
  Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
  exit 1
}
"#;

#[cfg(any(target_os = "windows", test))]
pub(super) fn windows_desktop_upgrade_handoff_command(
    script_path: &Path,
    marker_path: &Path,
    target: &Path,
) -> Command {
    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(script_path)
        .args(["-MarkerPath"])
        .arg(marker_path)
        .arg("-TargetPath")
        .arg(target);
    command
}

#[cfg(target_os = "macos")]
pub(super) fn macos_app_bundle_from_exe_path(exe_path: &Path) -> Option<PathBuf> {
    exe_path
        .ancestors()
        .find(|path| path.file_name().and_then(|name| name.to_str()) == Some("Bifrost.app"))
        .map(Path::to_path_buf)
}
