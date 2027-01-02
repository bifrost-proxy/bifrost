use super::*;

#[derive(Debug)]
pub(super) struct ChildProgressWatch {
    data_dir: PathBuf,
    target_version: String,
    source: String,
    last_updated_at: Option<String>,
}

impl ChildProgressWatch {
    pub(super) fn new(data_dir: &Path, target_version: &str, source: &str) -> Self {
        let mut watch = Self {
            data_dir: data_dir.to_path_buf(),
            target_version: target_version.to_string(),
            source: source.to_string(),
            last_updated_at: None,
        };
        // The parent transaction may already own a matching Checking record.
        // Seed it without treating that pre-child state as fresh activity.
        let _ = watch.observe_activity();
        watch
    }

    pub(super) fn observe_activity(&mut self) -> bool {
        let path = bifrost_core::upgrade_progress::progress_file_path(&self.data_dir);
        let Ok(content) = fs::read_to_string(path) else {
            return false;
        };
        let Ok(progress) =
            serde_json::from_str::<bifrost_core::upgrade_progress::UpgradeProgress>(&content)
        else {
            return false;
        };
        if !progress.is_active()
            || progress.target_version.as_deref() != Some(self.target_version.as_str())
            || progress.source.as_deref() != Some(self.source.as_str())
            || progress.updated_at.is_empty()
        {
            return false;
        }
        if self.last_updated_at.as_deref() == Some(progress.updated_at.as_str()) {
            return false;
        }
        self.last_updated_at = Some(progress.updated_at);
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DesktopCompanionMode {
    CallerManaged,
    DesktopHandoff,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) const DESKTOP_UPGRADE_SHUTDOWN_ARG: &str = "--bifrost-upgrade-shutdown";
#[cfg(any(target_os = "macos", target_os = "windows"))]
const DESKTOP_UPGRADE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);
#[cfg(any(target_os = "macos", target_os = "windows"))]
const DESKTOP_UPGRADE_INTERNAL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

impl DesktopCompanionMode {
    pub(super) fn child_receipt(
        self,
        verify: impl FnOnce() -> Result<(), BifrostError>,
    ) -> Result<colored::ColoredString, BifrostError> {
        match self {
            Self::DesktopHandoff => Ok(
                "Desktop update accepted; waiting for restart and service readiness.".bright_cyan(),
            ),
            Self::CallerManaged => {
                verify()?;
                Ok("✓ Bifrost desktop app updated successfully.".bright_green())
            }
        }
    }

    fn progress_source(self) -> &'static str {
        match self {
            Self::CallerManaged => "cli-upgrade",
            Self::DesktopHandoff => "desktop",
        }
    }
}

pub(super) fn desktop_companion_mode(
    desktop_handoff_supported: bool,
    desktop_process_running: bool,
    webview_origin: bool,
) -> DesktopCompanionMode {
    if desktop_handoff_supported && desktop_process_running && webview_origin {
        DesktopCompanionMode::DesktopHandoff
    } else {
        DesktopCompanionMode::CallerManaged
    }
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) fn should_request_desktop_shutdown_before_update(
    desktop_handoff_supported: bool,
    desktop_process_running: bool,
    webview_origin: bool,
) -> bool {
    desktop_handoff_supported && desktop_process_running && !webview_origin
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn running_desktop_process(app_path: &Path) -> Option<(u32, PathBuf)> {
    use sysinfo::{ProcessesToUpdate, System};

    let mut system = System::new().ok()?;
    system.refresh_processes(ProcessesToUpdate::All, true);
    select_running_desktop_process(
        app_path,
        std::process::id(),
        cfg!(target_os = "windows"),
        system.processes().iter().filter_map(|(pid, process)| {
            process
                .exe()
                .map(|executable| (pid.as_u32(), executable.to_path_buf()))
        }),
    )
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) fn select_running_desktop_process(
    app_path: &Path,
    self_pid: u32,
    is_windows: bool,
    processes: impl IntoIterator<Item = (u32, PathBuf)>,
) -> Option<(u32, PathBuf)> {
    processes.into_iter().find(|(pid, executable)| {
        if *pid == self_pid {
            return false;
        }
        if is_windows {
            windows_paths_match(executable, app_path)
        } else {
            #[cfg(any(test, target_os = "macos"))]
            {
                paths_match_after_canonicalization(
                    executable,
                    &app_path.join("Contents/MacOS/bifrost-desktop"),
                )
            }
            #[cfg(not(any(test, target_os = "macos")))]
            {
                executable.starts_with(app_path)
            }
        }
    })
}

#[cfg(any(test, target_os = "macos"))]
fn paths_match_after_canonicalization(left: &Path, right: &Path) -> bool {
    left == right
        || left
            .canonicalize()
            .ok()
            .zip(right.canonicalize().ok())
            .is_some_and(|(left, right)| left == right)
}

#[cfg(any(test, target_os = "macos"))]
pub(super) fn path_is_within(candidate: &Path, root: &Path) -> bool {
    candidate.starts_with(root)
        || candidate
            .canonicalize()
            .ok()
            .zip(root.canonicalize().ok())
            .is_some_and(|(candidate, root)| candidate.starts_with(root))
}

// An executable inside the app bundle is not necessarily owned by Desktop:
// external MCP hosts can run the bundled CLI long after the shell exits.
#[cfg(any(test, target_os = "macos"))]
#[derive(Debug)]
pub(super) struct BundleProcess {
    pub pid: u32,
    pub parent: Option<u32>,
    pub start_time: u64,
    pub independent_mcp: bool,
    pub executable: Option<PathBuf>,
}

#[cfg(any(test, target_os = "macos"))]
pub(super) fn macos_bundle_blockers(
    app_path: &Path,
    self_pid: u32,
    processes: &[BundleProcess],
    allow_shell_descendants: bool,
) -> Vec<u32> {
    let shell = app_path.join("Contents/MacOS/bifrost-desktop");
    let by_pid: std::collections::HashMap<_, _> = processes
        .iter()
        .map(|process| (process.pid, process))
        .collect();
    let is_shell = |process: &BundleProcess| {
        process
            .executable
            .as_ref()
            .is_some_and(|exe| paths_match_after_canonicalization(exe, &shell))
    };
    let mut self_ancestors = std::collections::HashSet::new();
    if let Some(mut current) = by_pid.get(&self_pid).copied() {
        for _ in 0..processes.len() {
            let Some(parent) = current.parent.and_then(|pid| by_pid.get(&pid).copied()) else {
                break;
            };
            if parent.pid == current.pid
                || parent.pid == self_pid
                || parent.start_time > current.start_time
                || !self_ancestors.insert(parent.pid)
            {
                break;
            }
            current = parent;
        }
    }
    let shell_owned = |process: &BundleProcess| {
        let mut current = process;
        for _ in 0..processes.len() {
            if is_shell(current) {
                return true;
            }
            let Some(parent) = current.parent.and_then(|pid| by_pid.get(&pid).copied()) else {
                return false;
            };
            if parent.pid == current.pid || parent.start_time > current.start_time {
                return false;
            }
            current = parent;
        }
        false
    };
    let mut blockers: Vec<_> = processes
        .iter()
        .filter(|process| {
            process.pid != self_pid
                && process
                    .executable
                    .as_ref()
                    .is_some_and(|exe| path_is_within(exe, app_path))
                && !(allow_shell_descendants && !process.independent_mcp && shell_owned(process))
                && !(self_ancestors.contains(&process.pid)
                    && !is_shell(process)
                    && !process.independent_mcp)
        })
        .map(|process| process.pid)
        .collect();
    blockers.sort_unstable();
    blockers
}

#[cfg(any(test, target_os = "macos"))]
pub(super) fn macos_independent_bundle_user(
    app_path: &Path,
    executable: Option<&Path>,
    name: &std::ffi::OsStr,
    cmd: &[std::ffi::OsString],
) -> bool {
    let Some(executable) = executable.filter(|exe| path_is_within(exe, app_path)) else {
        return false;
    };
    let shell = app_path.join("Contents/MacOS/bifrost-desktop");
    if paths_match_after_canonicalization(executable, &shell) {
        return false;
    }
    // A stdio MCP session belongs to the agent host even when that host is a
    // descendant of Desktop. If arguments cannot be read, do not grant another
    // bundled process Desktop ownership merely because of its ancestry.
    name == "Bifrost MCP" || cmd.is_empty() || cmd.iter().skip(1).any(|arg| arg == "mcp")
}

#[cfg(any(test, target_os = "macos"))]
mod bundle_mcp;
#[cfg(target_os = "macos")]
pub(crate) use bundle_mcp::release_retired_mcp;

/// Read-only throughout package preparation and shell shutdown. Only the
/// verified swap may release old servers, never the requesting agent hosts.
pub(crate) fn ensure_desktop_bundle_replaceable(
    app_path: &Path,
    allow_shell_descendants: bool,
) -> Result<(), BifrostError> {
    #[cfg(target_os = "macos")]
    bundle_mcp::preflight(app_path, allow_shell_descendants)?;
    #[cfg(not(target_os = "macos"))]
    let _ = (app_path, allow_shell_descendants);
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn running_desktop_shell_process(app_path: &Path) -> Option<(u32, PathBuf)> {
    use sysinfo::{ProcessesToUpdate, System};

    let expected_executable = desktop_shell_executable(app_path);
    let mut system = System::new().ok()?;
    system.refresh_processes(ProcessesToUpdate::All, true);
    let self_pid = std::process::id();
    select_running_desktop_shell_process(
        &expected_executable,
        system.processes().iter().filter_map(|(pid, process)| {
            let pid_u32 = pid.as_u32();
            (pid_u32 != self_pid)
                .then(|| {
                    process
                        .exe()
                        .map(|executable| (pid_u32, executable.to_path_buf()))
                })
                .flatten()
        }),
    )
}

#[cfg(target_os = "macos")]
pub(super) fn desktop_shell_executable(app_path: &Path) -> PathBuf {
    app_path.join("Contents/MacOS/bifrost-desktop")
}

#[cfg(target_os = "windows")]
pub(super) fn desktop_shell_executable(app_path: &Path) -> PathBuf {
    app_path.to_path_buf()
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) fn select_running_desktop_shell_process(
    expected_executable: &Path,
    processes: impl IntoIterator<Item = (u32, PathBuf)>,
) -> Option<(u32, PathBuf)> {
    processes.into_iter().find(|(_, executable)| {
        #[cfg(target_os = "windows")]
        {
            windows_paths_match(executable, expected_executable)
        }
        #[cfg(not(target_os = "windows"))]
        {
            paths_match_after_canonicalization(executable, expected_executable)
        }
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn installed_desktop_app_is_running(app_path: &Path) -> bool {
    running_desktop_process(app_path).is_some()
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn installed_desktop_app_is_running(_app_path: &Path) -> bool {
    false
}

pub(crate) fn desktop_app_is_running(app_path: &Path) -> bool {
    installed_desktop_app_is_running(app_path)
}

pub(crate) fn shutdown_running_desktop_for_app_upgrade(
    app_path: &Path,
) -> Result<(), BifrostError> {
    request_running_desktop_shutdown(app_path)
}

pub(crate) fn restore_desktop_after_failed_app_upgrade(
    app_path: &Path,
    desktop_was_shut_down: bool,
    original_error: BifrostError,
    relaunch: impl FnOnce(&Path) -> Result<(), BifrostError>,
) -> BifrostError {
    restore_desktop_after_failed_companion(
        app_path,
        desktop_was_shut_down,
        original_error,
        relaunch,
    )
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn request_running_desktop_shutdown(app_path: &Path) -> Result<(), BifrostError> {
    ensure_desktop_bundle_replaceable(app_path, true)?;
    println!(
        "{}",
        "Requesting the running desktop shell to release its installed files...".bright_cyan()
    );
    let Some((pid, _)) = running_desktop_process(app_path) else {
        // The shell exited between discovery and the shutdown request, which
        // already gives the installer the required released-file state.
        return wait_for_desktop_bundle_release(app_path);
    };

    if let Some((_, executable)) = running_desktop_shell_process(app_path) {
        let internal_result = command_output_with_timeout(
            &executable,
            &[DESKTOP_UPGRADE_SHUTDOWN_ARG.to_string()],
            DESKTOP_UPGRADE_INTERNAL_SHUTDOWN_TIMEOUT,
        );
        if let Ok(output) = &internal_result {
            if output.status != TimedCommandStatus::Success {
                eprintln!(
                    "{} {}",
                    "⚠ Desktop shell did not accept the internal shutdown request; trying the platform fallback."
                        .bright_yellow(),
                    summarize_command_output(output).dimmed()
                );
            }
        } else if let Err(error) = &internal_result {
            eprintln!(
                "{} {}",
                "⚠ Could not send the internal desktop shutdown request; trying the platform fallback."
                    .bright_yellow(),
                error.to_string().dimmed()
            );
        }
    } else {
        eprintln!(
            "{}",
            "⚠ Could not locate the running desktop shell; trying the platform fallback."
                .bright_yellow()
        );
    }

    if wait_for_desktop_app_exit(app_path, DESKTOP_UPGRADE_INTERNAL_SHUTDOWN_TIMEOUT) {
        return wait_for_desktop_bundle_release(app_path);
    }

    let legacy_result = request_legacy_desktop_shutdown(pid, app_path);
    if wait_for_desktop_app_exit(app_path, DESKTOP_UPGRADE_SHUTDOWN_TIMEOUT) {
        return wait_for_desktop_bundle_release(app_path);
    }
    let fallback_detail = legacy_result
        .err()
        .map(|error| format!("; platform fallback also reported: {error}"))
        .unwrap_or_default();
    Err(BifrostError::Config(format!(
        "desktop shell did not exit within {} seconds; refusing to replace files that may still be locked{}",
        DESKTOP_UPGRADE_SHUTDOWN_TIMEOUT.as_secs(),
        fallback_detail
    )))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn request_running_desktop_shutdown(_app_path: &Path) -> Result<(), BifrostError> {
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn wait_for_desktop_bundle_release(app_path: &Path) -> Result<(), BifrostError> {
    #[cfg(target_os = "macos")]
    {
        let deadline = Instant::now() + DESKTOP_UPGRADE_INTERNAL_SHUTDOWN_TIMEOUT;
        loop {
            match ensure_desktop_bundle_replaceable(app_path, false) {
                Ok(()) => return Ok(()),
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => thread::sleep(Duration::from_millis(150)),
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = app_path;
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn wait_for_desktop_app_exit(app_path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !installed_desktop_app_is_running(app_path) {
            return true;
        }
        thread::sleep(Duration::from_millis(150));
    }
    !installed_desktop_app_is_running(app_path)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn request_legacy_desktop_shutdown(pid: u32, app_path: &Path) -> Result<(), BifrostError> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("osascript");
        command.args(macos_desktop_quit_args(app_path));
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let _ = app_path;
        let mut command = Command::new("taskkill");
        command.args(["/PID", &pid.to_string(), "/T"]);
        command
    };
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(BifrostError::Io)?;
    if !status.success() {
        return Err(BifrostError::Config(format!(
            "platform desktop shutdown request for PID {pid} failed with status {status}"
        )));
    }
    Ok(())
}

#[cfg(any(test, target_os = "macos"))]
pub(super) fn macos_desktop_quit_args(app_path: &Path) -> Vec<std::ffi::OsString> {
    [
        "-e",
        "on run argv",
        "-e",
        "set appPath to item 1 of argv",
        "-e",
        "using terms from application \"Finder\"",
        "-e",
        "tell application appPath to quit",
        "-e",
        "end using terms from",
        "-e",
        "end run",
        "--",
    ]
    .into_iter()
    .map(std::ffi::OsString::from)
    .chain(std::iter::once(app_path.as_os_str().to_owned()))
    .collect()
}

pub(super) fn windows_paths_match(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    }
    normalized(left) == normalized(right)
}

pub(super) fn installed_desktop_app_path() -> Option<PathBuf> {
    select_installed_desktop_app_path(desktop_app_install_candidates(), |path| {
        installed_desktop_app_is_running(path)
    })
}

pub(super) fn select_installed_desktop_app_path(
    candidates: impl IntoIterator<Item = PathBuf>,
    is_running: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let candidates: Vec<_> = candidates.into_iter().collect();
    candidates
        .iter()
        .find(|path| is_running(path))
        .cloned()
        .or_else(|| candidates.into_iter().find(|path| path.exists()))
}

pub(super) fn desktop_app_install_candidates() -> Vec<PathBuf> {
    if let Some(dir) = env::var_os("BIFROST_APP_INSTALL_DIR") {
        return vec![resolve_desktop_app_path(&PathBuf::from(dir))];
    }

    #[cfg(target_os = "macos")]
    {
        let mut candidates = Vec::new();
        candidates.push(PathBuf::from("/Applications/Bifrost.app"));
        if let Some(home) = env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join("Applications").join("Bifrost.app"));
        }
        candidates
    }
    #[cfg(target_os = "windows")]
    {
        windows_desktop_app_install_candidates_from_roots(
            [
                "LOCALAPPDATA",
                "ProgramFiles",
                "ProgramW6432",
                "ProgramFiles(x86)",
            ]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from),
        )
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Vec::new()
    }
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn windows_desktop_app_install_candidates_from_roots(
    roots: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    for root in roots {
        let candidate = root.join("Bifrost").join("bifrost-desktop.exe");
        if !candidates
            .iter()
            .any(|existing| windows_paths_match(existing, &candidate))
        {
            candidates.push(candidate);
        }
    }
    candidates
}

pub(super) fn resolve_desktop_app_path(app_dir: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        app_dir.join("Bifrost.app")
    }
    #[cfg(target_os = "windows")]
    {
        app_dir.join("bifrost-desktop.exe")
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        app_dir.join("Bifrost")
    }
}

pub(super) struct PreparedDesktopPackage {
    path: PathBuf,
    owned_temp_file: bool,
}

impl PreparedDesktopPackage {
    pub(super) fn new(path: PathBuf, owned_temp_file: bool) -> Self {
        Self {
            path,
            owned_temp_file,
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn retain_if_pending_desktop_install(&mut self, data_dir: &Path) {
        if crate::commands::app::desktop_pending_install_guard_is_active(data_dir) {
            self.owned_temp_file = false;
        }
    }
}

pub(super) fn retain_prepared_desktop_package_if_pending(
    prepared: Option<&mut PreparedDesktopPackage>,
    succeeded: bool,
) {
    if !succeeded {
        return;
    }
    if let (Some(pkg), Ok(data_dir)) = (prepared, get_bifrost_dir()) {
        pkg.retain_if_pending_desktop_install(&data_dir);
    }
}

impl Drop for PreparedDesktopPackage {
    fn drop(&mut self) {
        if self.owned_temp_file {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(super) fn prepare_desktop_package_before_cli_mutation(
    target_version: &str,
    behavior: UpgradeBehavior,
    runtime_is_desktop_owned: bool,
) -> Result<Option<PreparedDesktopPackage>, BifrostError> {
    if (!runtime_is_desktop_owned && !behavior.require_desktop_app_update)
        || !behavior.update_desktop_app
    {
        return Ok(None);
    }
    let Some(app_path) = installed_desktop_app_path() else {
        return Ok(None);
    };
    if crate::commands::app::installed_desktop_app_is_target_version(&app_path, target_version) {
        return Ok(None);
    }
    ensure_desktop_bundle_replaceable(&app_path, true)?;
    if env::var_os("BIFROST_APP_UPGRADE_TEST_PACKAGE").is_some() {
        return Ok(None);
    }
    let desktop_process_running = installed_desktop_app_is_running(&app_path);
    let webview_origin = env_flag(WEBVIEW_UPGRADE_ORIGIN_ENV);
    let mode = desktop_companion_mode(
        cfg!(any(target_os = "macos", target_os = "windows")),
        desktop_process_running,
        webview_origin,
    );
    let (path, owned) = crate::commands::app::download_desktop_package_for_companion(
        target_version,
        mode.progress_source(),
    )?;
    Ok(Some(PreparedDesktopPackage::new(path, owned)))
}

#[cfg(test)]
pub(super) fn post_upgrade_desktop_app_args(
    target_version: &str,
    app_dir: Option<&Path>,
    mode: DesktopCompanionMode,
) -> Vec<String> {
    post_upgrade_desktop_app_args_with_package(target_version, app_dir, mode, None)
}

pub(super) fn post_upgrade_desktop_app_args_with_package(
    target_version: &str,
    app_dir: Option<&Path>,
    mode: DesktopCompanionMode,
    package_path: Option<&Path>,
) -> Vec<String> {
    let mut args = vec![
        "app".to_string(),
        "upgrade".to_string(),
        "--no-cli".to_string(),
        "--source".to_string(),
        mode.progress_source().to_string(),
        "--version".to_string(),
        target_version.to_string(),
    ];
    if let Some(package) = package_path {
        args.push("--package".to_string());
        args.push(package.to_string_lossy().into_owned());
    }
    if let Some(app_dir) = app_dir {
        args.push("--app-dir".to_string());
        args.push(app_dir.to_string_lossy().into_owned());
    }
    args.push("-y".to_string());
    args
}

pub(super) fn desktop_companion_environment(
    mode: DesktopCompanionMode,
) -> Vec<(&'static str, &'static str)> {
    let mut environment = Vec::new();
    if mode == DesktopCompanionMode::DesktopHandoff {
        environment.push((DESKTOP_UPGRADE_HANDOFF_ENV, "1"));
    }
    environment
}

#[cfg(test)]
pub(super) fn update_desktop_app_after_upgrade_best_effort(
    executable: &Path,
    target_version: &str,
) {
    report_desktop_app_update_best_effort(update_desktop_app_after_upgrade(
        executable,
        target_version,
    ));
}

pub(super) fn report_desktop_app_update_best_effort(result: Result<(), BifrostError>) {
    if let Err(error) = result {
        eprintln!(
            "{} {}",
            "⚠ Bifrost desktop app update failed; continuing CLI upgrade.".bright_yellow(),
            error.to_string().dimmed()
        );
        eprintln!(
            "{}",
            "  Retry manually with: bifrost app upgrade --no-cli -y".dimmed()
        );
    }
}

// Same schema consumed by Desktop's upgrade_handoff module. Terminal-driven
// and detached CLI-delegated upgrades need this marker too: a normal App launch
// otherwise loses both the original owner and a non-default port during the
// shutdown gap, and also needs the pinned target_version for terminal progress.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) fn caller_managed_relaunch_marker(
    runtime: &RuntimeInfo,
    app_pid: u32,
    app_path: &Path,
    target_version: &str,
) -> serde_json::Value {
    let desktop_owned = runtime.start_mode == RuntimeStartMode::Desktop;
    serde_json::json!({
        "schema_version": 1,
        "created_at_ms": chrono::Utc::now().timestamp_millis(),
        "old_app_pid": app_pid,
        "old_core_pid": desktop_owned.then_some(runtime.pid),
        "observed_external_core_pid": (!desktop_owned).then_some(runtime.pid),
        "proxy_port": runtime.port,
        "app_target": app_path,
        "target_version": target_version,
    })
}

/// Write `desktop-upgrade-relaunch.json` before shutting down a running Desktop
/// shell from `bifrost app upgrade`, unless an outer caller (such as
/// `desktop_companion`) has already persisted a handoff marker.
pub(crate) fn write_relaunch_marker_for_running_desktop(
    data_dir: &Path,
    app_path: &Path,
    target_version: &str,
) -> Result<Option<String>, BifrostError> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let marker_path = data_dir.join("desktop-upgrade-relaunch.json");
        if marker_path.is_file() {
            return Ok(None);
        }
        let live_runtime = read_runtime_info().filter(|runtime| {
            crate::process::discover_bifrost_runtime(runtime.port)
                .is_some_and(|observed| observed.pid == runtime.pid)
        });
        let Some(runtime) = live_runtime else {
            return Ok(None);
        };
        let app_pid = running_desktop_shell_process(app_path).map_or(0, |(pid, _)| pid);
        let payload =
            caller_managed_relaunch_marker(&runtime, app_pid, app_path, target_version).to_string();
        fs::create_dir_all(data_dir).map_err(BifrostError::Io)?;
        fs::write(&marker_path, &payload).map_err(BifrostError::Io)?;
        Ok(Some(payload))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (data_dir, app_path, target_version);
        Ok(None)
    }
}

pub(crate) fn cleanup_relaunch_marker_if_unchanged(data_dir: &Path, expected_payload: &str) {
    let path = data_dir.join("desktop-upgrade-relaunch.json");
    if fs::read_to_string(&path).ok().as_deref() == Some(expected_payload) {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
pub(super) fn update_desktop_app_after_upgrade(
    executable: &Path,
    target_version: &str,
) -> Result<(), BifrostError> {
    update_desktop_app_with_runtime(executable, target_version, None)
}

#[cfg(test)]
pub(super) fn update_desktop_app_with_runtime(
    executable: &Path,
    target_version: &str,
    runtime_snapshot: Option<RuntimeInfo>,
) -> Result<(), BifrostError> {
    update_desktop_app_with_runtime_and_package(executable, target_version, runtime_snapshot, None)
}

pub(super) fn update_desktop_app_with_runtime_and_package(
    executable: &Path,
    target_version: &str,
    runtime_snapshot: Option<RuntimeInfo>,
    prepared_package: Option<&Path>,
) -> Result<(), BifrostError> {
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let _ = &runtime_snapshot;
    let Some(app_path) = installed_desktop_app_path() else {
        return Ok(());
    };

    println!();
    println!(
        "{} {}",
        "Detected installed Bifrost desktop app:".bright_cyan(),
        app_path.display()
    );
    if crate::commands::app::installed_desktop_app_is_target_version(&app_path, target_version) {
        println!(
            "{}",
            format!(
                "✓ Bifrost desktop app is already on target version (v{}); leaving its installation and process state unchanged.",
                target_version
            )
            .bright_green()
        );
        return Ok(());
    }
    ensure_desktop_bundle_replaceable(&app_path, true)?;
    println!("{}", "Updating Bifrost desktop app...".bright_cyan());

    let desktop_process_running = installed_desktop_app_is_running(&app_path);
    let webview_origin = env_flag(WEBVIEW_UPGRADE_ORIGIN_ENV);
    let mode = desktop_companion_mode(
        cfg!(any(target_os = "macos", target_os = "windows")),
        desktop_process_running,
        webview_origin,
    );
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let desktop_was_shut_down = should_request_desktop_shutdown_before_update(
        true,
        desktop_process_running,
        webview_origin,
    );
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let desktop_was_shut_down = false;

    // Never shut down a running Desktop app before its installer package is
    // already staged locally: a download failure must leave the running Desktop
    // untouched instead of tearing down the active proxy mid-flight.
    let downloaded_package = if desktop_was_shut_down
        && prepared_package.is_none()
        && env::var_os("BIFROST_APP_UPGRADE_TEST_PACKAGE").is_none()
    {
        let (path, owned) = crate::commands::app::download_desktop_package_for_companion(
            target_version,
            mode.progress_source(),
        )?;
        Some(PreparedDesktopPackage::new(path, owned))
    } else {
        None
    };
    let effective_package =
        prepared_package.or_else(|| downloaded_package.as_ref().map(|p| p.path()));
    // Validate before asking Desktop to stop. Keep the mount alive while
    // the child copies from it, so the verified DMG need not be mounted twice.
    #[cfg(target_os = "macos")]
    let prepared = if desktop_was_shut_down {
        let override_path = env::var_os("BIFROST_APP_UPGRADE_TEST_PACKAGE").map(PathBuf::from);
        effective_package
            .or(override_path.as_deref())
            .map(|path| {
                crate::commands::app::MacPackage::prepare(
                    path,
                    &app_path,
                    target_version,
                    mode.progress_source(),
                )
            })
            .transpose()?
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let effective_package = prepared
        .as_ref()
        .map(|p| p.bundle.as_path())
        .or(effective_package);
    let parent_lock_data_dir = get_bifrost_dir()?;

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let previous_runtime = runtime_snapshot.or_else(capture_desktop_runtime_for_recovery);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let relaunch_snapshot = if mode == DesktopCompanionMode::CallerManaged {
        previous_runtime.as_ref().map(|runtime| {
            let app_pid = running_desktop_shell_process(&app_path).map_or(0, |(pid, _)| pid);
            caller_managed_relaunch_marker(runtime, app_pid, &app_path, target_version)
        })
    } else {
        None
    };
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if desktop_was_shut_down {
        request_running_desktop_shutdown(&app_path).map_err(|error| {
            recover_desktop_after_failed_shutdown(&app_path, error, previous_runtime.as_ref())
        })?;
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if let Some(snapshot) = &relaunch_snapshot {
        let marker_result = fs::write(
            parent_lock_data_dir.join("desktop-upgrade-relaunch.json"),
            snapshot.to_string(),
        )
        .map_err(BifrostError::Io);
        marker_result.map_err(|error| {
            if desktop_was_shut_down {
                recover_desktop_after_failed_shutdown(&app_path, error, previous_runtime.as_ref())
            } else {
                error
            }
        })?;
    }
    let args = post_upgrade_desktop_app_args_with_package(
        target_version,
        app_path.parent(),
        mode,
        effective_package,
    );
    let environment = desktop_companion_environment(mode);
    let progress_watch = (mode == DesktopCompanionMode::DesktopHandoff).then(|| {
        ChildProgressWatch::new(
            &parent_lock_data_dir,
            target_version,
            mode.progress_source(),
        )
    });
    let result = match command_output_with_timeout_and_env_streaming(
        executable,
        &args,
        Duration::from_secs(POST_UPGRADE_APP_UPDATE_STALL_TIMEOUT_SECS),
        Duration::from_secs(UPGRADE_CHILD_PROGRESS_HEARTBEAT_SECS),
        &environment,
        Some(&parent_lock_data_dir),
        progress_watch,
    ) {
        Ok(output) if output.status == TimedCommandStatus::Success => {
            if mode == DesktopCompanionMode::DesktopHandoff
                && child_scheduled_desktop_handoff(&parent_lock_data_dir, target_version)
            {
                mark_desktop_handoff_scheduled();
            }
            // Keep readiness failures in the same recovery path as child errors.
            mode.child_receipt(|| {
                #[cfg(target_os = "macos")]
                if desktop_was_shut_down {
                    verify_desktop_relaunch(&app_path, previous_runtime.as_ref(), target_version)?;
                }
                Ok(())
            })
            .map(|receipt| println!("{receipt}"))
        }
        Ok(output) => {
            let reason = summarize_command_output(&output);
            Err(BifrostError::Config(format!(
                "desktop app update command failed: {reason}"
            )))
        }
        Err(error) => Err(BifrostError::Config(format!(
            "could not run desktop app update: {error}"
        ))),
    };
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let result = result.map_err(|error| {
        if let Some(snapshot) = &relaunch_snapshot {
            let path = parent_lock_data_dir.join("desktop-upgrade-relaunch.json");
            if fs::read_to_string(&path).ok().as_deref() == Some(snapshot.to_string().as_str()) {
                let _ = fs::remove_file(path);
            }
        }
        if desktop_was_shut_down {
            return recover_desktop_after_failed_shutdown(
                &app_path,
                error,
                previous_runtime.as_ref(),
            );
        }
        error
    });
    result
}

pub(super) fn finish_already_latest_upgrade(
    latest_version: &str,
    behavior: UpgradeBehavior,
) -> Result<(), BifrostError> {
    if !behavior.restart_if_already_latest && !behavior.update_desktop_app {
        let install_method = detect_install_method();
        if let (Ok(data_dir), Ok(executable)) = (
            get_bifrost_dir(),
            restart_executable_for_install_method(&install_method),
        ) {
            refresh_browser_host_launchers_after_upgrade_best_effort(&data_dir, &executable);
        }
        return Ok(());
    }
    let install_method = detect_install_method();
    finish_already_latest_upgrade_for_method(latest_version, behavior, &install_method)
}

pub(super) fn finish_already_latest_upgrade_for_method(
    latest_version: &str,
    behavior: UpgradeBehavior,
    install_method: &InstallMethod,
) -> Result<(), BifrostError> {
    let restart_executable = match restart_executable_for_install_method(install_method) {
        Ok(executable) => executable,
        Err(error) if behavior.require_desktop_app_update => return Err(error),
        Err(_) => return Ok(()),
    };
    if let Ok(data_dir) = get_bifrost_dir() {
        refresh_browser_host_launchers_after_upgrade_best_effort(&data_dir, &restart_executable);
    }
    let should_restart_proxy = behavior.restart_if_already_latest && behavior.restart_proxy;
    if should_restart_proxy {
        println!(
            "{}",
            "  On-disk binary is current; restarting any running proxy so it adopts this version."
                .bright_cyan()
        );
    }
    finish_already_latest_upgrade_steps(
        behavior,
        || update_desktop_companion(&restart_executable, latest_version, behavior),
        || maybe_restart_running_proxy(&restart_executable),
    )
}

pub(super) fn finish_already_latest_upgrade_steps(
    behavior: UpgradeBehavior,
    update_desktop: impl FnOnce() -> Result<(), BifrostError>,
    restart_proxy: impl FnOnce() -> Result<(), BifrostError>,
) -> Result<(), BifrostError> {
    finish_upgrade_steps(
        behavior.restart_if_already_latest && behavior.restart_proxy,
        update_desktop,
        restart_proxy,
    )
}

#[cfg(test)]
pub(super) fn finish_installed_upgrade(
    restart_executable: &Path,
    latest_version: &str,
    behavior: UpgradeBehavior,
) -> Result<(), BifrostError> {
    finish_installed_upgrade_with_package(restart_executable, latest_version, behavior, None)
}

pub(super) fn finalize_installed_cli_upgrade(
    restart_executable: &Path,
    target_version: &str,
    behavior: UpgradeBehavior,
    is_node_package_manager: bool,
    runtime_is_desktop_owned: bool,
    finish: impl FnOnce() -> Result<(), BifrostError>,
) -> Result<(), BifrostError> {
    finalize_installed_cli_upgrade_with_desktop_check(
        restart_executable,
        target_version,
        behavior,
        is_node_package_manager,
        runtime_is_desktop_owned,
        finish,
        || {
            installed_desktop_app_path().is_some_and(|app_path| {
                crate::commands::app::installed_desktop_app_is_target_version(
                    &app_path,
                    target_version,
                )
            })
        },
    )
}

pub(super) fn finalize_installed_cli_upgrade_with_desktop_check(
    restart_executable: &Path,
    target_version: &str,
    behavior: UpgradeBehavior,
    is_node_package_manager: bool,
    runtime_is_desktop_owned: bool,
    finish: impl FnOnce() -> Result<(), BifrostError>,
    desktop_is_at_target: impl FnOnce() -> bool,
) -> Result<(), BifrostError> {
    let preserve_cli_rollback = runtime_is_desktop_owned
        && !behavior.restart_proxy
        && behavior.update_desktop_app
        && behavior.require_desktop_app_update
        && !is_node_package_manager;
    if is_node_package_manager {
        verify_installed_cli_target_version(restart_executable, target_version)?;
    } else if preserve_cli_rollback {
        verify_installed_cli_target_version_keeping_backup(restart_executable, target_version)?;
    } else {
        verify_installed_cli_target_version_or_restore(restart_executable, target_version)?;
    }
    install_skills_after_upgrade_best_effort(restart_executable);
    if let Ok(data_dir) = get_bifrost_dir() {
        refresh_browser_host_launchers_after_upgrade_best_effort(&data_dir, restart_executable);
    }
    let finish_result = finish();
    if preserve_cli_rollback {
        // Only roll back the CLI binary when Desktop did not already reach the
        // target version (for example, if Desktop was already replaced and only
        // post-install relaunch failed, rolling back the CLI would create a
        // split old-CLI / new-Desktop state).
        if finish_result.is_ok() || desktop_is_at_target() {
            cleanup_binary_backup(restart_executable);
        } else {
            restore_binary_backup_best_effort(restart_executable);
        }
    }
    finish_result
}

pub(super) fn finish_installed_upgrade_with_package(
    restart_executable: &Path,
    latest_version: &str,
    behavior: UpgradeBehavior,
    prepared_package: Option<&Path>,
) -> Result<(), BifrostError> {
    finish_installed_upgrade_steps(
        behavior,
        || {
            update_desktop_companion_with_package(
                restart_executable,
                latest_version,
                behavior,
                prepared_package,
            )
        },
        || maybe_restart_running_proxy(restart_executable),
    )
}

pub(super) fn finish_installed_upgrade_steps(
    behavior: UpgradeBehavior,
    update_desktop: impl FnOnce() -> Result<(), BifrostError>,
    restart_proxy: impl FnOnce() -> Result<(), BifrostError>,
) -> Result<(), BifrostError> {
    finish_upgrade_steps(behavior.restart_proxy, update_desktop, restart_proxy)
}

fn finish_upgrade_steps(
    should_restart_proxy: bool,
    update_desktop: impl FnOnce() -> Result<(), BifrostError>,
    restart_proxy: impl FnOnce() -> Result<(), BifrostError>,
) -> Result<(), BifrostError> {
    // `start -d` returns only after daemon readiness. Desktop can then reuse
    // that server instead of racing it during the old/new process gap. A
    // failed CLI restart must not launch Desktop and silently change ownership.
    if should_restart_proxy {
        restart_proxy()?;
    }
    update_desktop()
}

/// Snapshot the actual running instance before initiating a shutdown. A stale
/// runtime file is not evidence of a service that needs to be restarted.
pub(crate) fn capture_desktop_runtime_for_recovery() -> Option<RuntimeInfo> {
    read_runtime_info().filter(|runtime| {
        crate::process::discover_bifrost_runtime(runtime.port)
            .is_some_and(|observed| observed.pid == runtime.pid)
    })
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) fn recovery_runtime_matches(
    expected: &RuntimeInfo,
    observed: &RuntimeInfo,
    recorded: &RuntimeInfo,
) -> bool {
    observed.pid == recorded.pid
        && observed.port == expected.port
        && recorded.port == expected.port
        && recorded.start_mode == expected.start_mode
        && expected
            .system_proxy_enabled
            .is_none_or(|enabled| recorded.system_proxy_enabled == Some(enabled))
}

/// A failed shutdown may already have closed the shell, or it may have
/// stopped only its core. Never start a duplicate shell, but explicitly
/// verify the original service after either outcome.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(super) fn restore_desktop_after_shutdown_failure(
    app_path: &Path,
    original_error: BifrostError,
    is_running: impl FnOnce(&Path) -> bool,
    relaunch: impl FnOnce(&Path) -> Result<(), BifrostError>,
    verify: impl FnOnce() -> Result<(), BifrostError>,
) -> BifrostError {
    let error = restore_desktop_after_failed_companion(
        app_path,
        !is_running(app_path),
        original_error,
        relaunch,
    );
    match verify() {
        Ok(()) => error,
        Err(recovery_error) => BifrostError::Config(format!(
            "{error}; prior desktop runtime recovery not verified: {recovery_error}"
        )),
    }
}

pub(crate) fn recover_desktop_after_failed_shutdown(
    app_path: &Path,
    error: BifrostError,
    previous_runtime: Option<&RuntimeInfo>,
) -> BifrostError {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        restore_desktop_after_shutdown_failure(
            app_path,
            error,
            installed_desktop_app_is_running,
            crate::commands::app::restart_desktop_app,
            || verify_previous_runtime_recovery(previous_runtime),
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (app_path, previous_runtime);
        error
    }
}

/// LaunchServices acknowledging an open request is not proof that the
/// shell and the original profile are back. An external CLI may legitimately
/// stay at a different version during an app-only update.
#[cfg(target_os = "macos")]
pub(crate) fn verify_desktop_relaunch(
    app: &Path,
    previous: Option<&RuntimeInfo>,
    target: &str,
) -> Result<(), BifrostError> {
    let deadline = Instant::now() + DESKTOP_UPGRADE_SHUTDOWN_TIMEOUT;
    while !desktop_app_is_running(app) {
        if Instant::now() >= deadline {
            return Err(BifrostError::Config(
                "Desktop relaunch not confirmed after installation".into(),
            ));
        }
        thread::sleep(Duration::from_millis(200));
    }
    if let Some(expected) = previous {
        let required = (expected.start_mode == RuntimeStartMode::Desktop).then_some(target);
        verify_runtime(Some(expected), required)?;
    }
    Ok(())
}

/// Verify actual Admin health for the original profile; a launch receipt
/// alone cannot prove that the old service and system proxy intent are back.
pub(crate) fn verify_previous_runtime_recovery(
    previous_runtime: Option<&RuntimeInfo>,
) -> Result<(), BifrostError> {
    verify_runtime(previous_runtime, None)
}

fn verify_runtime(
    previous_runtime: Option<&RuntimeInfo>,
    version: Option<&str>,
) -> Result<(), BifrostError> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let Some(expected) = previous_runtime else {
            return Err(BifrostError::Config(
                "no previously verified runtime snapshot".into(),
            ));
        };
        let deadline = Instant::now() + DESKTOP_UPGRADE_SHUTDOWN_TIMEOUT;
        loop {
            if let (Some(observed), Some(recorded)) = (
                crate::process::discover_runtime_version(expected.port, version),
                read_runtime_info(),
            ) {
                if recovery_runtime_matches(expected, &observed, &recorded) {
                    eprintln!(
                        "{}",
                        "✓ Bifrost service is responding at its original port and ownership."
                            .bright_green()
                    );
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(BifrostError::Config(format!(
                    "no matching responsive Bifrost runtime at original port {} (expected {:?} ownership)",
                    expected.port, expected.start_mode
                )));
            }
            thread::sleep(Duration::from_millis(200));
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (previous_runtime, version);
        Ok(())
    }
}

pub(super) fn restore_desktop_after_failed_companion(
    app_path: &Path,
    desktop_was_shut_down: bool,
    original_error: BifrostError,
    relaunch: impl FnOnce(&Path) -> Result<(), BifrostError>,
) -> BifrostError {
    if !desktop_was_shut_down {
        return original_error;
    }
    eprintln!(
        "{}",
        "⚠ Desktop app update failed after shutdown; relaunching the previous shell."
            .bright_yellow()
    );
    match relaunch(app_path) {
        Ok(()) => {
            eprintln!(
                "{}",
                "✓ Previous Bifrost desktop shell relaunch requested.".bright_green()
            );
            original_error
        }
        Err(relaunch_error) => BifrostError::Config(format!(
            "{original_error}; previous desktop shell relaunch also failed: {relaunch_error}"
        )),
    }
}

pub(super) fn child_scheduled_desktop_handoff(data_dir: &Path, target_version: &str) -> bool {
    let progress = bifrost_core::upgrade_progress::read_progress(data_dir);
    progress.phase == bifrost_core::upgrade_progress::UpgradePhase::Restarting
        && progress.source.as_deref() == Some("desktop")
        && progress.target_version.as_deref() == Some(target_version)
}
