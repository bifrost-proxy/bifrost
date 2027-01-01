use super::*;

#[cfg(any(target_os = "windows", test))]
pub(super) struct WindowsDesktopInstallSnapshot {
    pub(super) install_dir: PathBuf,
    pub(super) backup: tempfile::TempDir,
    pub(super) had_previous_install: bool,
}

#[cfg(any(target_os = "windows", test))]
impl WindowsDesktopInstallSnapshot {
    fn capture(install_dir: &Path) -> Result<Self, BifrostError> {
        let backup =
            tempfile::tempdir().map_err(|error| BifrostError::Io(std::io::Error::other(error)))?;
        let had_previous_install = install_dir.exists();
        if had_previous_install {
            copy_dir_recursive(install_dir, backup.path())?;
        }
        Ok(Self {
            install_dir: install_dir.to_path_buf(),
            backup,
            had_previous_install,
        })
    }

    pub(super) fn restore(self) -> Result<(), BifrostError> {
        let parent = self.install_dir.parent().ok_or_else(|| {
            BifrostError::Config(format!(
                "desktop app install directory has no parent: {}",
                self.install_dir.display()
            ))
        })?;
        fs::create_dir_all(parent)?;
        let failed = parent.join(format!(".Bifrost.failed-upgrade-{}", std::process::id()));
        remove_path_if_exists(&failed)?;
        if self.install_dir.exists() {
            fs::rename(&self.install_dir, &failed)?;
        }

        let restore_result = if self.had_previous_install {
            copy_dir_recursive(self.backup.path(), &self.install_dir)
        } else {
            Ok(())
        };
        if let Err(error) = restore_result {
            let _ = remove_path_if_exists(&self.install_dir);
            if failed.exists() {
                let _ = fs::rename(&failed, &self.install_dir);
            }
            return Err(error);
        }
        remove_path_if_exists(&failed)
    }

    fn installed_tree_is_unchanged(&self) -> bool {
        self.had_previous_install
            && paths_have_same_contents(&self.install_dir, self.backup.path()).unwrap_or(false)
    }
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn paths_have_same_contents(left: &Path, right: &Path) -> io::Result<bool> {
    let left_metadata = fs::symlink_metadata(left)?;
    let right_metadata = fs::symlink_metadata(right)?;
    if left_metadata.file_type() != right_metadata.file_type() {
        return Ok(false);
    }

    if left_metadata.is_file() {
        if left_metadata.len() != right_metadata.len() {
            return Ok(false);
        }
        let mut left_file = fs::File::open(left)?;
        let mut right_file = fs::File::open(right)?;
        let mut left_buffer = [0_u8; 64 * 1024];
        let mut right_buffer = [0_u8; 64 * 1024];
        loop {
            let left_read = left_file.read(&mut left_buffer)?;
            let right_read = right_file.read(&mut right_buffer)?;
            if left_read != right_read || left_buffer[..left_read] != right_buffer[..right_read] {
                return Ok(false);
            }
            if left_read == 0 {
                return Ok(true);
            }
        }
    }

    if left_metadata.is_dir() {
        let mut left_entries = fs::read_dir(left)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        let mut right_entries = fs::read_dir(right)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        left_entries.sort();
        right_entries.sort();
        if left_entries != right_entries {
            return Ok(false);
        }
        for name in left_entries {
            if !paths_have_same_contents(&left.join(&name), &right.join(name))? {
                return Ok(false);
            }
        }
        return Ok(true);
    }

    Ok(false)
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn remove_path_if_exists(path: &Path) -> Result<(), BifrostError> {
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else if path.exists() {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn run_windows_desktop_install_transaction<T>(
    install_dir: &Path,
    install_and_verify: impl FnOnce() -> Result<T, BifrostError>,
) -> Result<T, BifrostError> {
    let snapshot = WindowsDesktopInstallSnapshot::capture(install_dir)?;
    finish_windows_desktop_install_transaction(snapshot, install_and_verify())
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn finish_windows_desktop_install_transaction<T>(
    snapshot: WindowsDesktopInstallSnapshot,
    install_result: Result<T, BifrostError>,
) -> Result<T, BifrostError> {
    let had_previous_install = snapshot.had_previous_install;
    match install_result {
        Ok(value) => Ok(value),
        Err(install_error) if snapshot.installed_tree_is_unchanged() => Err(BifrostError::Config(
            format!("{install_error}; previous desktop app unchanged"),
        )),
        Err(install_error) => match snapshot.restore() {
            Ok(()) => Err(BifrostError::Config(format!(
                "{install_error}; {}",
                if had_previous_install {
                    "previous desktop app restored"
                } else {
                    "failed desktop install removed"
                }
            ))),
            Err(rollback_error) => Err(BifrostError::Config(format!(
                "{install_error}; failed to restore previous desktop app: {rollback_error}"
            ))),
        },
    }
}

pub(super) fn install_desktop_package_verified(
    package: &Path,
    install_dir: &Path,
    install_path: &Path,
    target_version: &str,
    progress_source: &str,
) -> Result<(), BifrostError> {
    let install_and_verify = || {
        install_desktop_package(
            package,
            install_dir,
            install_path,
            target_version,
            progress_source,
        )?;
        verify_installed_desktop_target_version(install_path, target_version)
    };
    #[cfg(target_os = "windows")]
    {
        run_windows_desktop_install_transaction(install_dir, install_and_verify)
    }
    #[cfg(not(target_os = "windows"))]
    {
        install_and_verify()
    }
}

pub(super) fn acquire_top_level_app_upgrade_lock(
    progress_source: &str,
    target_version: &str,
) -> Result<Option<fs::File>, BifrostError> {
    let dir = data_dir();
    if crate::commands::upgrade_background::parent_upgrade_lock_is_valid(&dir)
        && (progress_source == CALLER_MANAGED_PROGRESS_SOURCE
            || desktop_upgrade_handoff_managed(progress_source))
    {
        return Ok(None);
    }
    use crate::commands::upgrade_background::UpgradeLockAttempt;
    match crate::commands::upgrade_background::try_acquire_upgrade_lock_attempt(&dir) {
        Ok(UpgradeLockAttempt::Acquired(lock)) => Ok(Some(lock)),
        Ok(UpgradeLockAttempt::PendingDesktopHandoff) => Err(BifrostError::Config(
            "Desktop app update handoff is already pending".to_string(),
        )),
        Ok(UpgradeLockAttempt::Contended) => Err(BifrostError::Config(
            "Upgrade is already running in another process".to_string(),
        )),
        Err(error) => {
            let error = BifrostError::Config(format!(
                "Failed to acquire the cross-process upgrade lock: {error}"
            ));
            write_app_failed_progress(target_version, progress_source, &error);
            Err(error)
        }
    }
}

pub(super) fn write_app_failed_progress(
    target_version: &str,
    progress_source: &str,
    error: &BifrostError,
) {
    write_app_progress(
        UpgradePhase::Failed,
        "Desktop app update failed",
        Some(target_version.to_string()),
        progress_source,
        None,
        Some(error.to_string()),
    );
}

pub(super) fn skip_desktop_restart() -> bool {
    env::var("BIFROST_APP_SKIP_RESTART")
        .map(|value| matches!(value.as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

#[cfg(any(target_os = "windows", test))]
pub(super) const DESKTOP_PENDING_INSTALL_FILE: &str = "desktop-upgrade-pending-install.json";
#[cfg(any(target_os = "windows", test))]
pub(super) const DESKTOP_PENDING_INSTALL_SCHEMA_VERSION: u8 = 1;

#[cfg(any(target_os = "windows", test))]
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(super) struct PendingDesktopInstall {
    pub(super) schema_version: u8,
    pub(super) created_at_ms: u64,
    pub(super) package_path: String,
    pub(super) target_version: String,
    #[serde(default)]
    pub(super) package_owned_by_updater: bool,
}

#[cfg(any(target_os = "windows", test))]
pub(super) fn should_defer_desktop_install(
    progress_source: &str,
    package: &Path,
    windows: bool,
    handoff_managed: bool,
) -> bool {
    if !windows || progress_source != "desktop" || !handoff_managed {
        return false;
    }
    matches!(
        package.extension().and_then(|value| value.to_str()),
        Some(extension) if extension.eq_ignore_ascii_case("msi") || extension.eq_ignore_ascii_case("exe")
    )
}

#[cfg(target_os = "windows")]
pub(super) fn should_defer_current_desktop_install(progress_source: &str, package: &Path) -> bool {
    should_defer_desktop_install(
        progress_source,
        package,
        true,
        desktop_upgrade_handoff_managed(progress_source),
    )
}

#[cfg(not(target_os = "windows"))]
#[allow(dead_code)]
pub(super) fn should_defer_current_desktop_install(
    _progress_source: &str,
    _package: &Path,
) -> bool {
    false
}

pub(super) fn desktop_upgrade_handoff_managed(source: &str) -> bool {
    source == "desktop"
        && env::var(DESKTOP_UPGRADE_HANDOFF_ENV)
            .map(|value| matches!(value.as_str(), "1" | "true" | "yes"))
            .unwrap_or(false)
}

pub(super) fn should_write_app_progress(source: &str) -> bool {
    source != CALLER_MANAGED_PROGRESS_SOURCE
}

/// Consume an Admin-issued one-time detached upgrade execution token and clear
/// both internal markers so child processes cannot inherit them.
pub(super) fn consume_detached_upgrade_exec_authorization(data_dir: &Path) -> (bool, bool) {
    let token = env::var(bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV).ok();
    let detached_flag = env::var(bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV)
        .map(|value| matches!(value.as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    env::remove_var(bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV);
    env::remove_var(bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV);
    let authorized = token.is_some_and(|token| {
        bifrost_core::upgrade_progress::consume_detached_upgrade_exec_token(data_dir, &token)
    });
    (authorized, authorized && detached_flag)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AppUpgradeEntryDecision {
    ProceedInline,
    DelegateToAdmin,
    RejectInlineInProcessTree,
}

pub(super) fn decide_app_upgrade_entry(
    operation: AppOperation,
    dry_run: bool,
    package_provided: bool,
    has_undelegatable_options: bool,
    desktop_running: bool,
    managed_or_detached: bool,
    risk: Option<&crate::commands::upgrade::process_tree::SelfTerminationRisk>,
) -> AppUpgradeEntryDecision {
    if operation != AppOperation::Upgrade || dry_run || managed_or_detached {
        return AppUpgradeEntryDecision::ProceedInline;
    }
    let Some(risk) = risk else {
        return AppUpgradeEntryDecision::ProceedInline;
    };
    if !has_undelegatable_options {
        return AppUpgradeEntryDecision::DelegateToAdmin;
    }
    if matches!(
        risk,
        crate::commands::upgrade::process_tree::SelfTerminationRisk::ExternalWorkerEnv
    ) && package_provided
        && !desktop_running
    {
        return AppUpgradeEntryDecision::ProceedInline;
    }
    AppUpgradeEntryDecision::RejectInlineInProcessTree
}

pub(super) struct AppUpgradeGuardContext<'a> {
    pub(super) data_dir: &'a Path,
    pub(super) install_path: &'a Path,
    pub(super) operation: AppOperation,
    pub(super) dry_run: bool,
    pub(super) package_provided: bool,
    pub(super) has_undelegatable_options: bool,
    pub(super) progress_source: &'a str,
    pub(super) desktop_handoff_managed: bool,
    pub(super) detached_exec_authorized: bool,
}

pub(super) fn guard_app_upgrade_process_tree(
    ctx: &AppUpgradeGuardContext<'_>,
) -> Result<bool, BifrostError> {
    let managed_child =
        crate::commands::upgrade_background::parent_upgrade_lock_is_valid(ctx.data_dir)
            && (ctx.progress_source == CALLER_MANAGED_PROGRESS_SOURCE
                || ctx.desktop_handoff_managed);
    let managed_or_detached =
        managed_child || ctx.desktop_handoff_managed || ctx.detached_exec_authorized;
    if ctx.operation != AppOperation::Upgrade || ctx.dry_run || managed_or_detached {
        return Ok(false);
    }

    let risk = crate::commands::upgrade::external_worker::detect_self_termination_risk(
        ctx.data_dir,
        Some(ctx.install_path),
    );
    match decide_app_upgrade_entry(
        ctx.operation,
        ctx.dry_run,
        ctx.package_provided,
        ctx.has_undelegatable_options,
        crate::commands::upgrade::desktop_app_is_running(ctx.install_path),
        managed_or_detached,
        risk.as_ref(),
    ) {
        AppUpgradeEntryDecision::ProceedInline => Ok(false),
        AppUpgradeEntryDecision::DelegateToAdmin => {
            let risk = risk.expect("delegation requires detected risk");
            crate::commands::upgrade::external_worker::delegate_upgrade_for_risk(&risk)?;
            Ok(true)
        }
        AppUpgradeEntryDecision::RejectInlineInProcessTree => {
            let risk = risk.expect("rejection requires detected risk");
            Err(BifrostError::Config(format!(
                "Cannot run inline `bifrost app upgrade` with custom options (--package/--version/--app-dir/--no-cli) from inside {} because Admin delegation cannot faithfully preserve those options and stopping Desktop would terminate this process. Run the upgrade from an external terminal instead.",
                risk.describe()
            )))
        }
    }
}

pub(super) fn should_defer_completed_progress_to_relaunched_desktop(
    is_detached_desktop_upgrade: bool,
    skip_restart: bool,
    wrote_relaunch_marker: bool,
) -> bool {
    is_detached_desktop_upgrade && !skip_restart && wrote_relaunch_marker
}

pub(crate) fn download_desktop_package_for_companion(
    version: &str,
    progress_source: &str,
) -> Result<(PathBuf, bool), BifrostError> {
    if let Some(path) = env::var_os("BIFROST_APP_UPGRADE_TEST_PACKAGE") {
        return Ok((PathBuf::from(path), false));
    }
    download_desktop_package(version, progress_source).map(|path| (path, true))
}

pub(super) fn download_desktop_package(
    version: &str,
    progress_source: &str,
) -> Result<PathBuf, BifrostError> {
    if let Some(path) = env::var_os("BIFROST_APP_UPGRADE_TEST_PACKAGE") {
        return Ok(PathBuf::from(path));
    }

    let url = release_asset_url(version)?;
    let target = DesktopTarget::current().ok_or_else(|| {
        BifrostError::Config(
            "desktop app update is supported on macOS and Windows only".to_string(),
        )
    })?;
    let package_name = release_asset_name(version, target);
    let package_path = env::temp_dir().join(format!(
        "bifrost-desktop-upgrade-{}-{}",
        std::process::id(),
        package_name
    ));

    println!(
        "{} {}",
        "Downloading desktop app:".bright_cyan(),
        url.dimmed()
    );
    write_app_progress(
        UpgradePhase::Downloading,
        "Downloading desktop app…",
        Some(version.to_string()),
        progress_source,
        Some(0.0),
        None,
    );
    let mut response = bifrost_core::github_blocking_reqwest_client_builder()
        .build()
        .map_err(|error| BifrostError::Network(format!("failed to build HTTP client: {error}")))?
        .get(&url)
        .send()
        .map_err(|error| BifrostError::Network(format!("failed to download {url}: {error}")))?;
    if !response.status().is_success() {
        return Err(BifrostError::Network(format!(
            "failed to download {url}: HTTP {}",
            response.status()
        )));
    }
    let total = response.content_length();
    let mut file = fs::File::create(&package_path)?;
    let mut downloaded = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    let mut last_report = Instant::now() - Duration::from_secs(1);
    let started = Instant::now();

    loop {
        let read = response.read(&mut buffer).map_err(BifrostError::Io)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read]).map_err(BifrostError::Io)?;
        downloaded += read as u64;

        if last_report.elapsed() >= Duration::from_millis(250) {
            let percent = total
                .filter(|total| *total > 0)
                .map(|total| ((downloaded as f64 / total as f64) * 100.0).clamp(0.0, 100.0));
            let progress_line = download_progress_line(downloaded, total, started);
            let _ = write_terminal_download_progress(&progress_line, false, &mut io::stdout());
            write_app_progress(
                UpgradePhase::Downloading,
                progress_line,
                Some(version.to_string()),
                progress_source,
                percent,
                None,
            );
            last_report = Instant::now();
        }
    }
    file.flush().map_err(BifrostError::Io)?;

    let progress_line = download_progress_line(downloaded, total, started);
    let _ = write_terminal_download_progress(&progress_line, true, &mut io::stdout());

    if downloaded == 0 {
        return Err(BifrostError::Network(format!(
            "failed to download {url}: empty response"
        )));
    }

    write_app_progress(
        UpgradePhase::Downloading,
        "Desktop app downloaded",
        Some(version.to_string()),
        progress_source,
        Some(100.0),
        None,
    );
    Ok(package_path)
}

pub(super) fn write_terminal_download_progress(
    progress_line: &str,
    finish_line: bool,
    output: &mut impl Write,
) -> io::Result<()> {
    if finish_line {
        writeln!(output, "\r{progress_line}")?;
    } else {
        write!(output, "\r{progress_line}")?;
    }
    output.flush()
}

#[cfg(target_os = "macos")]
pub(super) fn install_macos_dmg(
    package: &Path,
    install_path: &Path,
    target_version: &str,
    progress_source: &str,
) -> Result<(), BifrostError> {
    let prepared = MacPackage::prepare(package, install_path, target_version, progress_source)?;
    copy_dir_replace(
        &prepared.bundle,
        install_path,
        target_version,
        progress_source,
    )?;
    clear_macos_xattrs(install_path);
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn mount_macos_dmg(
    package: &Path,
    target_version: &str,
    progress_source: &str,
) -> Result<PathBuf, BifrostError> {
    let mut command = Command::new("hdiutil");
    command
        .args(["attach", "-nobrowse", "-readonly"])
        .arg(package);
    let output = run_desktop_install_command_output(command, target_version, progress_source)?;
    if !output.status.success() {
        return Err(BifrostError::Config(format!(
            "failed to attach dmg: {}",
            output.stderr.trim()
        )));
    }
    let stdout = output.stdout;
    let mount = stdout
        .lines()
        .filter_map(|line| line.split('\t').next_back())
        .map(str::trim)
        .find(|part| part.starts_with("/Volumes/"))
        .map(PathBuf::from)
        .ok_or_else(|| BifrostError::Parse("failed to find mounted dmg volume".to_string()))?;
    Ok(mount)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn install_macos_dmg(
    _package: &Path,
    _install_path: &Path,
    _target_version: &str,
    _progress_source: &str,
) -> Result<(), BifrostError> {
    Err(BifrostError::Config(
        "dmg desktop packages can only be installed on macOS".to_string(),
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn clear_macos_xattrs(path: &Path) {
    let _ = Command::new("xattr")
        .args(["-cr"])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("xattr")
        .args(["-d", "com.apple.provenance"])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("xattr")
        .args(["-d", "com.apple.quarantine"])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(target_os = "macos"))]
pub(super) fn clear_macos_xattrs(_path: &Path) {}

#[cfg(target_os = "windows")]
pub(super) fn install_windows_zip(package: &Path, install_path: &Path) -> Result<(), BifrostError> {
    let bytes = fs::read(package)?;
    let reader = Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|error| BifrostError::Parse(format!("failed to open zip: {error}")))?;
    let temp_dir =
        tempfile::tempdir().map_err(|error| BifrostError::Io(io::Error::other(error)))?;
    archive
        .extract(temp_dir.path())
        .map_err(|error| BifrostError::Parse(format!("failed to extract zip: {error}")))?;
    let source = find_file_named(temp_dir.path(), WINDOWS_APP_EXE)
        .or_else(|| find_file_named(temp_dir.path(), WINDOWS_LEGACY_APP_EXE))
        .ok_or_else(|| {
            BifrostError::NotFound(format!(
                "{WINDOWS_APP_EXE} not found in {}",
                package.display()
            ))
        })?;
    if let Some(parent) = install_path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(source, install_path)?;
    Ok(())
}

#[cfg(not(target_os = "windows"))]
pub(super) fn install_windows_zip(
    _package: &Path,
    _install_path: &Path,
) -> Result<(), BifrostError> {
    Err(BifrostError::Config(
        "zip desktop packages are only supported for Windows installs".to_string(),
    ))
}

#[cfg(target_os = "windows")]
fn find_file_named(root: &Path, file_name: &str) -> Option<PathBuf> {
    for entry in fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file_named(&path, file_name) {
                return Some(found);
            }
        } else if path.file_name().and_then(|name| name.to_str()) == Some(file_name) {
            return Some(path);
        }
    }
    None
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(super) fn sanitize_relaunch_desktop_command(command: &mut Command) {
    command
        .env_remove(bifrost_core::EXTERNAL_CLI_WORKER_ENV)
        .env_remove(bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV)
        .env_remove(bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV)
        .env_remove(DESKTOP_UPGRADE_HANDOFF_ENV)
        .env_remove(crate::commands::upgrade::WEBVIEW_UPGRADE_ORIGIN_ENV)
        .env_remove(crate::commands::upgrade_background::PARENT_UPGRADE_LOCK_TOKEN_ENV)
        .env_remove(crate::commands::upgrade_background::PARENT_UPGRADE_LOCK_OWNER_PID_ENV)
        .env_remove("BIFROST_DESKTOP_CORE")
        .env_remove("BIFROST_DESKTOP_STARTUP_SESSION_ID")
        .env_remove("BIFROST_DETACHED_DAEMON_CHILD")
        .env_remove("BIFROST_SYSTEM_PROXY_RECOVERY_GENERATION_INTERNAL");
}

pub(crate) fn restart_desktop_app(install_path: &Path) -> Result<(), BifrostError> {
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.arg(install_path).stdin(Stdio::null());
        sanitize_relaunch_desktop_command(&mut command);
        let output = command.output().map_err(BifrostError::Io)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(BifrostError::Config(format!(
                "failed to relaunch desktop app {} via `open` ({}){}",
                install_path.display(),
                output.status,
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                }
            )));
        }
    }
    #[cfg(target_os = "windows")]
    {
        let mut command = Command::new(install_path);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        sanitize_relaunch_desktop_command(&mut command);
        command.spawn().map_err(BifrostError::Io)?;
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = install_path;
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
// The Windows helper may wait 30s for the App, 30s for its core, and 10m for
// the installer. Keep both the cross-process guard and relaunch marker alive
// beyond that 11-minute execution budget, with room for WebView polling and
// process scheduling before the helper starts.
pub(super) const DESKTOP_PENDING_INSTALL_STALE_AFTER_MS: u64 = 15 * 60 * 1000;

#[cfg(any(target_os = "windows", test))]
pub(crate) fn desktop_pending_install_guard_is_active(data_dir: &Path) -> bool {
    let path = data_dir.join(DESKTOP_PENDING_INSTALL_FILE);
    let Ok(content) = fs::read_to_string(path) else {
        return false;
    };
    let Ok(pending) = serde_json::from_str::<PendingDesktopInstall>(&content) else {
        return false;
    };
    if pending.schema_version != DESKTOP_PENDING_INSTALL_SCHEMA_VERSION {
        return false;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);
    now_ms
        .checked_sub(pending.created_at_ms)
        .map(|age| age <= DESKTOP_PENDING_INSTALL_STALE_AFTER_MS)
        .unwrap_or(true)
}

#[cfg(not(any(target_os = "windows", test)))]
pub(crate) fn desktop_pending_install_guard_is_active(_data_dir: &Path) -> bool {
    false
}

#[cfg(target_os = "windows")]
pub(super) fn defer_desktop_install_to_handoff(
    package: &Path,
    target_version: &str,
    package_owned_by_updater: bool,
) -> Result<(), BifrostError> {
    let dir = data_dir();
    fs::create_dir_all(&dir)?;
    let created_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0);
    let pending = PendingDesktopInstall {
        schema_version: DESKTOP_PENDING_INSTALL_SCHEMA_VERSION,
        created_at_ms,
        package_path: package.to_string_lossy().into_owned(),
        target_version: target_version.to_string(),
        package_owned_by_updater,
    };
    let content = serde_json::to_string_pretty(&pending).map_err(|error| {
        BifrostError::Config(format!(
            "failed to encode deferred desktop installer: {error}"
        ))
    })?;
    fs::write(
        dir.join(DESKTOP_PENDING_INSTALL_FILE),
        format!("{content}\n"),
    )?;
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
#[derive(Debug)]
pub(super) struct DesktopInstallCommandOutput {
    pub(super) status: std::process::ExitStatus,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn run_desktop_install_command(
    command: Command,
    target_version: &str,
    progress_source: &str,
) -> Result<std::process::ExitStatus, BifrostError> {
    Ok(run_desktop_install_command_output(command, target_version, progress_source)?.status)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn run_desktop_install_command_output(
    command: Command,
    target_version: &str,
    progress_source: &str,
) -> Result<DesktopInstallCommandOutput, BifrostError> {
    run_desktop_install_command_output_with_timeout(
        command,
        target_version,
        progress_source,
        DESKTOP_INSTALL_COMMAND_TIMEOUT,
        DESKTOP_INSTALL_COMMAND_HEARTBEAT,
        DESKTOP_INSTALL_TERMINAL_HEARTBEAT,
    )
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(super) fn run_desktop_install_command_output_with_timeout(
    mut command: Command,
    target_version: &str,
    progress_source: &str,
    timeout: Duration,
    heartbeat: Duration,
    terminal_heartbeat: Duration,
) -> Result<DesktopInstallCommandOutput, BifrostError> {
    let mut output_capture =
        crate::commands::streamed_output::StreamedOutputCapture::new().map_err(BifrostError::Io)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(output_capture.stdout_stdio().map_err(BifrostError::Io)?)
        .stderr(output_capture.stderr_stdio().map_err(BifrostError::Io)?)
        .spawn()
        .map_err(BifrostError::Io)?;
    let deadline = Instant::now() + timeout;
    let mut next_heartbeat = Instant::now() + heartbeat;
    let started = Instant::now();
    let mut next_terminal_heartbeat = Instant::now() + terminal_heartbeat;
    let status = loop {
        output_capture.forward_available();
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                output_capture.forward_available();
                return Err(BifrostError::Config(format!(
                    "desktop package installer timed out after {} seconds",
                    timeout.as_secs_f64()
                )));
            }
            Ok(None) => {
                if Instant::now() >= next_heartbeat {
                    write_app_progress(
                        UpgradePhase::Installing,
                        "Installing desktop app…",
                        Some(target_version.to_string()),
                        progress_source,
                        None,
                        None,
                    );
                    next_heartbeat = Instant::now() + heartbeat;
                }
                if Instant::now() >= next_terminal_heartbeat {
                    println!(
                        "  Installing desktop app... ({}s elapsed)",
                        started.elapsed().as_secs()
                    );
                    next_terminal_heartbeat = Instant::now() + terminal_heartbeat;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(BifrostError::Io(error)),
        }
    };
    output_capture.forward_available();
    let (stdout_text, stderr_text) = output_capture.read_all();
    Ok(DesktopInstallCommandOutput {
        status,
        stdout: stdout_text,
        stderr: stderr_text,
    })
}

pub(super) fn install_desktop_package(
    package: &Path,
    install_dir: &Path,
    install_path: &Path,
    target_version: &str,
    progress_source: &str,
) -> Result<(), BifrostError> {
    fs::create_dir_all(install_dir)?;

    if package.is_dir()
        && package.file_name().and_then(|name| name.to_str()) == Some(MACOS_APP_BUNDLE)
    {
        copy_dir_replace(package, install_path, target_version, progress_source)?;
        clear_macos_xattrs(install_path);
        return Ok(());
    }

    let extension = package
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match extension.as_str() {
        "dmg" => install_macos_dmg(package, install_path, target_version, progress_source),
        "exe" => run_windows_installer(package, &["/S"], target_version, progress_source),
        "msi" => run_windows_msi(package, install_dir, target_version, progress_source),
        "zip" => install_windows_zip(package, install_path),
        _ => Err(BifrostError::Config(format!(
            "unsupported desktop package type: {}",
            package.display()
        ))),
    }
}

/// Portable replacement for platforms without the macOS directory swap.
/// Restore the displaced bundle if the second rename fails.
#[cfg(any(test, not(target_os = "macos")))]
pub(super) fn publish_with_backup(
    staging: &Path,
    target: &Path,
    backup: &Path,
) -> Result<(), BifrostError> {
    if target.exists() {
        fs::rename(target, backup)?;
    }
    if let Err(error) = fs::rename(staging, target) {
        if backup.exists() {
            fs::rename(backup, target).map_err(|rollback| {
                BifrostError::Config(format!(
                    "{error}; unable to restore previous desktop from {}: {rollback}",
                    backup.display()
                ))
            })?;
        }
        let _ = fs::remove_dir_all(staging);
        return Err(BifrostError::Io(error));
    }
    let _ = fs::remove_dir_all(backup);
    Ok(())
}
