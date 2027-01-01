use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;

use bifrost_core::upgrade_progress::{
    consume_desktop_upgrade_origin_token_kind, is_stale, issue_detached_upgrade_exec_token,
    read_progress, write_progress, DesktopUpgradeOriginKind, UpgradePhase, UpgradeProgress,
    DEFAULT_STALE_SECS, DETACHED_DESKTOP_UPGRADE_ENV, DETACHED_UPGRADE_EXEC_TOKEN_ENV,
};
use bifrost_core::EXTERNAL_CLI_WORKER_ENV;
use bifrost_storage::data_dir;
use http_body_util::BodyExt;
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use serde::{Deserialize, Serialize};
use sysinfo::{Pid, ProcessesToUpdate, System};
use tracing::warn;

use super::{
    error_response, json_response, json_response_with_status, method_not_allowed, BoxBody,
};
use crate::metrics::SystemInfo;
use crate::resource_alerts::build_resource_alerts;
use crate::state::SharedAdminState;

mod skill_install;
mod version_companion;
use version_companion::{
    desktop_app_version_for_version_check, resolve_upgrade_target,
    standalone_cli_version_for_version_check,
};

const DESKTOP_INSTALL_SKILL_TIMEOUT: Duration = Duration::from_secs(20);
const UPGRADE_VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(40);
const DESKTOP_CORE_ENV: &str = "BIFROST_DESKTOP_CORE";
const DESKTOP_STARTUP_SESSION_ENV: &str = "BIFROST_DESKTOP_STARTUP_SESSION_ID";
const DETACHED_DAEMON_CHILD_ENV: &str = "BIFROST_DETACHED_DAEMON_CHILD";
const DESKTOP_UPGRADE_HANDOFF_ENV: &str = "BIFROST_DESKTOP_UPGRADE_HANDOFF";
const WEBVIEW_UPGRADE_ORIGIN_ENV: &str = "BIFROST_WEBVIEW_UPGRADE_ORIGIN_INTERNAL";
const DESKTOP_UPGRADE_ORIGIN_HEADER: &str = "x-bifrost-desktop-upgrade-origin";

fn upgrade_start_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub async fn handle_system(
    req: Request<Incoming>,
    state: SharedAdminState,
    path: &str,
) -> Response<BoxBody> {
    let method = req.method().clone();
    let query = req.uri().query().map(str::to_owned);
    let desktop_origin_token = req
        .headers()
        .get(DESKTOP_UPGRADE_ORIGIN_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);

    match path {
        "/api/system" | "/api/system/" => match method {
            Method::GET => get_system_info(state).await,
            _ => method_not_allowed(),
        },
        "/api/system/overview" => match method {
            Method::GET => get_overview(state).await,
            _ => method_not_allowed(),
        },
        "/api/system/memory" | "/api/system/memory/" => match method {
            Method::GET => get_memory_diagnostics(state).await,
            _ => method_not_allowed(),
        },
        "/api/system/version-check" => match method {
            Method::GET => check_version(state, query.as_deref()).await,
            _ => method_not_allowed(),
        },
        "/api/system/upgrade" => match method {
            Method::POST => {
                start_upgrade(state, query.as_deref(), desktop_origin_token.as_deref()).await
            }
            _ => method_not_allowed(),
        },
        "/api/system/upgrade/progress" => match method {
            Method::GET => get_upgrade_progress().await,
            _ => method_not_allowed(),
        },
        "/api/system/cli-install" => match method {
            Method::GET => get_cli_install_status().await,
            Method::POST => install_cli_from_desktop(req).await,
            _ => method_not_allowed(),
        },
        _ => error_response(StatusCode::NOT_FOUND, "Not Found"),
    }
}

async fn get_system_info(state: SharedAdminState) -> Response<BoxBody> {
    let info = SystemInfo::new(state.start_time);
    json_response(&info)
}

#[derive(Debug, serde::Serialize)]
struct ProcessMemoryInfo {
    pid: u32,
    /// 进程 RSS（KiB），来自 sysinfo
    rss_kib: u64,
    /// 进程虚拟内存（KiB），来自 sysinfo
    vms_kib: u64,
    /// 进程 CPU 使用率（%），来自 sysinfo
    cpu_usage_percent: f32,
    /// 系统总内存（KiB），来自 sysinfo
    system_total_kib: u64,
}

#[derive(Debug, serde::Serialize)]
struct AdminMemoryDiagnostics {
    system: SystemInfo,
    process: ProcessMemoryInfo,
    traffic_db: Option<serde_json::Value>,
    connections: serde_json::Value,
    stores: serde_json::Value,
}

async fn get_memory_diagnostics(state: SharedAdminState) -> Response<BoxBody> {
    // 进程级信息：这里做一次“即时刷新”，避免仅依赖 metrics 缓存。
    let pid_u32 = std::process::id();
    let pid = Pid::from_u32(pid_u32);
    let mut system = System::new_all().ok();
    if let Some(system) = &mut system {
        system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    }

    let (rss_kib, vms_kib, cpu_usage_percent) =
        if let Some(p) = system.as_ref().and_then(|s| s.process(pid)) {
            (p.memory(), p.virtual_memory(), p.cpu_usage())
        } else {
            warn!(pid = pid_u32, "[SYSTEM] sysinfo missing process info");
            (0, 0, 0.0)
        };

    let process = ProcessMemoryInfo {
        pid: pid_u32,
        rss_kib,
        vms_kib,
        cpu_usage_percent,
        system_total_kib: system.as_ref().map_or(0, System::total_memory),
    };

    let traffic_db = state.traffic_db_store.as_ref().map(|db| {
        let stats = db.stats();
        let cache = db.recent_cache_stats();
        serde_json::json!({
            "db": stats,
            "recent_cache": cache,
        })
    });

    // 连接/活跃对象：这些通常是“管理端页面关闭后依然可能占用内存”的主要线索。
    let ws_monitor_stats = state.connection_monitor.memory_stats();
    let tunnel_registry_active = state.connection_registry.active_count();
    let sse_total = state.sse_hub.connection_count();
    let sse_open = state.sse_hub.open_connection_count();

    let connections = serde_json::json!({
        "tunnel_registry_active": tunnel_registry_active,
        "ws_monitor": ws_monitor_stats,
        "sse": {
            "connections": sse_total,
            "open": sse_open,
        }
    });

    // 存储/缓存（主要是“内存侧的 pending/buffer”与“磁盘侧 size”同时给出，便于区分 RSS vs 磁盘占用）。
    let body_store = state.body_store.as_ref().map(|s| s.read().stats());
    let frame_store_stats = state.frame_store.as_ref().map(|s| {
        serde_json::json!({
            "disk": s.stats(),
            "memory": s.memory_stats(),
        })
    });
    let ws_payload_store = state.ws_payload_store.as_ref().map(|s| s.stats());
    let ws_payload_store_stats = state.ws_payload_store.as_ref().map(|s| {
        serde_json::json!({
            "disk": s.stats(),
            "memory": s.memory_stats(),
        })
    });
    let resource_alerts = build_resource_alerts(body_store.as_ref(), ws_payload_store.as_ref());

    let stores = serde_json::json!({
        "body_store": body_store,
        "frame_store": frame_store_stats,
        "ws_payload_store": ws_payload_store_stats,
        "resource_alerts": resource_alerts,
        "max_body_buffer_size": state.get_max_body_buffer_size(),
        "max_body_probe_size": state.get_max_body_probe_size(),
    });

    let out = AdminMemoryDiagnostics {
        system: SystemInfo::new(state.start_time),
        process,
        traffic_db,
        connections,
        stores,
    };

    json_response(&out)
}

async fn get_overview(state: SharedAdminState) -> Response<BoxBody> {
    let system_info = SystemInfo::new(state.start_time);
    let metrics = state.metrics_collector.get_current();
    let traffic_count = if let Some(ref db_store) = state.traffic_db_store {
        db_store.count()
    } else {
        0
    };

    let (rules_total, rules_enabled) = match state.rules_storage.load_all() {
        Ok(rules) => {
            let enabled = rules.iter().filter(|r| r.enabled).count();
            (rules.len(), enabled)
        }
        Err(_) => (0, 0),
    };

    let pending_count = if let Some(ref access_control) = state.access_control {
        let ac = access_control.read().await;
        ac.pending_authorization_count()
    } else {
        0
    };

    let overview = serde_json::json!({
        "system": system_info,
        "metrics": metrics,
        "rules": {
            "total": rules_total,
            "enabled": rules_enabled
        },
        "traffic": {
            "recorded": traffic_count
        },
        "server": {
            "port": state.port(),
            "admin_url": format!("http://127.0.0.1:{}/_bifrost/", state.port()),
            "desktop_owned": current_core_is_desktop_owned(&data_dir(), std::process::id(), state.port())
        },
        "pending_authorizations": pending_count
    });

    json_response(&overview)
}

async fn check_version(state: SharedAdminState, query: Option<&str>) -> Response<BoxBody> {
    let force_refresh = query
        .map(|q| q.contains("refresh=true") || q.contains("refresh=1"))
        .unwrap_or(false);
    let channel = parse_upgrade_channel(query);

    let response = check_unified_version_for_channel(state, force_refresh, channel).await;
    json_response(&response)
}

/// `POST /api/system/upgrade` — trigger an unattended background upgrade.
///
/// Returns `409 Conflict` when there is no newer version available or an
/// upgrade is already in flight (non-stale active progress). On success it
/// writes an initial `Checking` progress record, spawns a detached
/// `bifrost self-update --source admin` subprocess and returns `202 Accepted`
/// with the current progress snapshot. The server process owns channel
/// selection: the runtime owner selects both the component version gate and the
/// orchestrator, so a stale/conflicting UI query cannot start the wrong flow.
///
/// The upgrade is never executed inside the admin process: a CLI-owned core is
/// stopped and restarted by the detached subprocess, while a desktop-owned core
/// remains alive until the App handoff replaces it. The progress file survives
/// either handoff so the Web UI can read the terminal state after reconnecting.
async fn start_upgrade(
    state: SharedAdminState,
    query: Option<&str>,
    desktop_origin_token: Option<&str>,
) -> Response<BoxBody> {
    // Serialize check -> claim -> spawn. Without this process-local critical
    // section, two simultaneous Web UI POSTs can both observe an idle progress
    // file and launch competing installers/restarts.
    let _start_guard = upgrade_start_lock().lock().await;
    let dir = data_dir();
    let desktop_owned = current_core_is_desktop_owned(&dir, std::process::id(), state.port());
    let (requested_channel, channel, running_proxy) =
        upgrade_request_plan(query, desktop_owned, std::process::id(), state.port());
    let desktop_origin =
        validated_desktop_upgrade_origin(&dir, requested_channel, desktop_origin_token);
    if let Err(message) =
        validate_upgrade_request_channel(requested_channel, channel, desktop_origin)
    {
        return error_response(StatusCode::CONFLICT, message);
    }

    // Refuse if an upgrade is already running and still alive.
    let current = read_progress(&dir);
    if current.is_active() && !is_stale(&current, DEFAULT_STALE_SECS) {
        return error_response(StatusCode::CONFLICT, "An upgrade is already in progress");
    }

    // Confirm there is actually a newer version to upgrade to.
    // Always bypass the cached version check on explicit upgrade triggers so a
    // recently released version is never hidden behind a fresh cache entry.
    let target_version = match resolve_upgrade_target(
        check_unified_version_for_channel(state, true, channel),
        UPGRADE_VERSION_CHECK_TIMEOUT,
    )
    .await
    {
        Ok(target) => target,
        Err(error) => return error_response(error.status(), error.message()),
    };

    // Seed the channel so the Web UI sees movement immediately, before the
    // subprocess has had a chance to start writing.
    let initial = UpgradeProgress::new(UpgradePhase::Checking, "Checking for updates…")
        .with_target(Some(target_version.clone()))
        .with_source(Some(channel.progress_source().to_string()));
    write_progress(&dir, &initial);

    if let Err(error) = spawn_upgrade_process(
        &dir,
        channel,
        Some(target_version.as_str()),
        running_proxy,
        None,
        desktop_origin,
    ) {
        warn!(error = %error, "[SYSTEM] failed to spawn self-update subprocess");
        let failed = UpgradeProgress::new(UpgradePhase::Failed, "Upgrade failed to start")
            .with_target(Some(target_version))
            .with_source(Some(channel.progress_source().to_string()))
            .with_error(Some(error.to_string()));
        write_progress(&dir, &failed);
        return error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to start upgrade process",
        );
    }

    json_response_with_status(StatusCode::ACCEPTED, &initial)
}

/// `GET /api/system/upgrade/progress` — return the current upgrade progress.
///
/// A stale active record (no update within [`DEFAULT_STALE_SECS`]) is
/// normalized to `Failed` so the UI never hangs on a crashed/abandoned upgrade.
async fn get_upgrade_progress() -> Response<BoxBody> {
    let dir = data_dir();
    let progress = normalize_progress(read_progress(&dir));
    json_response(&progress)
}

#[derive(Debug, Deserialize, Default)]
struct CliInstallRequest {
    install_dir: Option<PathBuf>,
    install_skills: Option<bool>,
    dry_run: Option<bool>,
}

#[derive(Debug, Serialize)]
struct CliInstallResponse {
    installed: bool,
    install_path: String,
    install_dir: String,
    current_exe: String,
    in_path: bool,
    path_hint: Option<String>,
    skills_installed: Option<bool>,
    skills_message: Option<String>,
    dry_run: bool,
}

async fn get_cli_install_status() -> Response<BoxBody> {
    match build_cli_install_status(None, None, false) {
        Ok(response) => json_response(&response),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

async fn install_cli_from_desktop(req: Request<Incoming>) -> Response<BoxBody> {
    let request = match read_optional_cli_install_request(req).await {
        Ok(request) => request,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
    };
    match install_cli_from_current_exe(request) {
        Ok(response) => json_response(&response),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

async fn read_optional_cli_install_request(
    req: Request<Incoming>,
) -> Result<CliInstallRequest, String> {
    let bytes = req
        .into_body()
        .collect()
        .await
        .map_err(|error| format!("read request body: {error}"))?
        .to_bytes();
    if bytes.is_empty() {
        return Ok(CliInstallRequest::default());
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid request body: {error}"))
}

fn install_cli_from_current_exe(
    request: CliInstallRequest,
) -> Result<CliInstallResponse, std::io::Error> {
    let install_dir = resolve_cli_install_dir(request.install_dir);
    let install_path = install_dir.join(cli_binary_name());
    let current_exe = std::env::current_exe()?;
    let dry_run = request.dry_run.unwrap_or(false);

    if dry_run {
        return build_cli_install_status(Some(install_dir), Some(current_exe), true);
    }

    fs::create_dir_all(&install_dir)?;
    install_binary_atomically(&current_exe, &install_path)?;
    #[cfg(target_os = "macos")]
    clear_macos_xattrs(&install_path);

    let mut response = build_cli_install_status(Some(install_dir), Some(current_exe), false)?;
    response.installed = install_path.exists();

    if request.install_skills.unwrap_or(true) {
        let install_result =
            run_desktop_install_skill(&install_path, DESKTOP_INSTALL_SKILL_TIMEOUT);
        (response.skills_installed, response.skills_message) = skill_install::install_result_fields(
            install_result,
            skill_install::current_installed(),
        );
    } else {
        response.skills_installed = None;
        response.skills_message = Some("Bifrost AI skill installation skipped".to_string());
    }

    Ok(response)
}

#[derive(Debug, PartialEq, Eq)]
enum DesktopInstallSkillStatus {
    Success,
    Failed(String),
    TimedOut,
}

fn run_desktop_install_skill(
    install_path: &Path,
    timeout: Duration,
) -> std::io::Result<DesktopInstallSkillStatus> {
    let mut child = Command::new(install_path)
        .args(["install-skill", "--tool", "all", "-y"])
        .env("BIFROST_INSTALL_SKILL_SOURCE", "embedded")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;

    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(if status.success() {
                DesktopInstallSkillStatus::Success
            } else {
                DesktopInstallSkillStatus::Failed(format!(
                    "install-skill exited with status {status}"
                ))
            });
        }

        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(DesktopInstallSkillStatus::TimedOut);
        }

        thread::sleep(Duration::from_millis(100));
    }
}

fn build_cli_install_status(
    install_dir: Option<PathBuf>,
    current_exe: Option<PathBuf>,
    dry_run: bool,
) -> Result<CliInstallResponse, std::io::Error> {
    let install_dir = resolve_cli_install_dir(install_dir);
    let install_path = install_dir.join(cli_binary_name());
    let current_exe = match current_exe {
        Some(path) => path,
        None => std::env::current_exe()?,
    };
    let in_path = path_contains_dir(&install_dir);
    let skills_installed = skill_install::current_installed();
    Ok(CliInstallResponse {
        installed: install_path.exists(),
        install_path: install_path.display().to_string(),
        install_dir: install_dir.display().to_string(),
        current_exe: current_exe.display().to_string(),
        in_path,
        path_hint: if in_path {
            None
        } else {
            Some(cli_path_hint(&install_dir))
        },
        skills_installed,
        skills_message: skill_install::status_message(skills_installed),
        dry_run,
    })
}

fn resolve_cli_install_dir(override_dir: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir;
    }
    if let Some(dir) = std::env::var_os("BIFROST_INSTALL_DIR") {
        return PathBuf::from(dir);
    }
    #[cfg(windows)]
    {
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local_app_data).join("bifrost").join("bin");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".local").join("bin");
        }
    }
    std::env::temp_dir().join("bifrost-bin")
}

fn cli_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "bifrost.exe"
    }
    #[cfg(not(windows))]
    {
        "bifrost"
    }
}

fn install_binary_atomically(source: &Path, target: &Path) -> Result<(), std::io::Error> {
    if same_file_path(source, target)? {
        return Ok(());
    }

    let tmp = target.with_extension(format!(
        "{}.tmp.{}",
        target
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("bin"),
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    fs::copy(source, &tmp)?;
    #[cfg(unix)]
    {
        let mut permissions = fs::metadata(&tmp)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&tmp, permissions)?;
    }
    fs::rename(&tmp, target).or_else(|error| {
        let _ = fs::remove_file(target);
        fs::rename(&tmp, target).map_err(|_| error)
    })
}

fn same_file_path(source: &Path, target: &Path) -> Result<bool, std::io::Error> {
    let source = fs::canonicalize(source)?;
    let target = match fs::canonicalize(target) {
        Ok(target) => target,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };

    #[cfg(windows)]
    {
        Ok(source
            .to_string_lossy()
            .eq_ignore_ascii_case(&target.to_string_lossy()))
    }
    #[cfg(not(windows))]
    {
        Ok(source == target)
    }
}

fn path_contains_dir(dir: &Path) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths).any(|entry| {
                let entry = fs::canonicalize(&entry).unwrap_or(entry);
                let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
                entry == dir
            })
        })
        .unwrap_or(false)
}

fn cli_path_hint(dir: &Path) -> String {
    #[cfg(windows)]
    {
        format!(
            "Add {} to your Windows User PATH, then restart PowerShell/CMD.",
            dir.display()
        )
    }
    #[cfg(not(windows))]
    {
        format!(
            "Add `export PATH=\"{}:$PATH\"` to your shell profile.",
            dir.display()
        )
    }
}

#[cfg(target_os = "macos")]
fn clear_macos_xattrs(path: &Path) {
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

/// Normalize a progress snapshot for readers: a stale active record (no update
/// within [`DEFAULT_STALE_SECS`]) is mapped to `Failed` so the UI never hangs on
/// a crashed/abandoned upgrade process. Non-stale and terminal records pass
/// through unchanged.
fn normalize_progress(progress: UpgradeProgress) -> UpgradeProgress {
    if progress.is_active() && is_stale(&progress, DEFAULT_STALE_SECS) {
        return UpgradeProgress::new(UpgradePhase::Failed, "Upgrade process is not responding")
            .with_target(progress.target_version.clone())
            .with_source(progress.source.clone())
            .with_error(Some("Upgrade process stopped responding".to_string()));
    }
    progress
}

/// Spawn the detached upgrade orchestrator selected for the current runtime.
///
/// The binary is resolved via `current_exe()` (the admin server runs inside the
/// bifrost process, so `current_exe` is bifrost itself), falling back to a bare
/// `bifrost` looked up on `PATH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpgradeChannel {
    Cli,
    Desktop,
}

impl UpgradeChannel {
    fn progress_source(self) -> &'static str {
        match self {
            Self::Cli => "admin",
            Self::Desktop => "desktop",
        }
    }
}

async fn check_version_for_channel(
    state: SharedAdminState,
    force_refresh: bool,
    channel: UpgradeChannel,
) -> crate::VersionCheckResponse {
    if channel == UpgradeChannel::Desktop {
        if let Some(app_version) = desktop_app_version_for_version_check() {
            return state
                .version_checker
                .check_with_current_version(force_refresh, app_version)
                .await;
        }
    }
    state.version_checker.check(force_refresh).await
}

async fn check_unified_version_for_channel(
    state: SharedAdminState,
    force_refresh: bool,
    primary_channel: UpgradeChannel,
) -> crate::VersionCheckResponse {
    let primary = check_version_for_channel(state.clone(), force_refresh, primary_channel).await;
    let companion = match primary_channel {
        UpgradeChannel::Cli => {
            check_version_for_channel(state, false, UpgradeChannel::Desktop).await
        }
        UpgradeChannel::Desktop => {
            if desktop_version_check_uses_standalone_cli(current_core_is_desktop_owned(
                &data_dir(),
                std::process::id(),
                state.port(),
            )) {
                let standalone_cli_version =
                    tokio::task::spawn_blocking(standalone_cli_version_for_version_check)
                        .await
                        .ok()
                        .flatten();
                if let Some(cli_version) = standalone_cli_version {
                    state
                        .version_checker
                        .check_with_current_version(false, cli_version)
                        .await
                } else {
                    check_version_for_channel(state, false, UpgradeChannel::Cli).await
                }
            } else {
                // A desktop WebView can reuse a CLI-owned core. In that mode
                // the serving executable is the effective CLI companion; do
                // not skip it and accidentally select an inactive old copy
                // elsewhere on PATH (for example ~/.cargo/bin/bifrost).
                check_version_for_channel(state, false, UpgradeChannel::Cli).await
            }
        }
    };
    merge_companion_update(primary, companion)
}

fn merge_companion_update(
    mut primary: crate::VersionCheckResponse,
    companion: crate::VersionCheckResponse,
) -> crate::VersionCheckResponse {
    if !primary.has_update && companion.has_update {
        primary.has_update = true;
        primary.current_version = companion.current_version;
        primary.latest_version = companion.latest_version;
        primary.release_highlights = companion.release_highlights;
        primary.release_url = companion.release_url;
        primary.checked_at = companion.checked_at;
    }
    primary
}

fn desktop_version_check_uses_standalone_cli(desktop_core: bool) -> bool {
    desktop_core
}

fn parse_upgrade_channel(query: Option<&str>) -> UpgradeChannel {
    if query.unwrap_or_default().split('&').any(|part| {
        matches!(
            part,
            "channel=desktop" | "target=desktop" | "source=desktop"
        )
    }) {
        UpgradeChannel::Desktop
    } else {
        UpgradeChannel::Cli
    }
}

#[derive(Debug, Deserialize)]
struct RecordedRuntimeOwnership {
    pid: u32,
    port: u16,
    #[serde(default)]
    started_at_ms: Option<u64>,
    #[serde(rename = "runtime_start_mode", alias = "start_mode", default)]
    start_mode: Option<String>,
}

fn read_matching_runtime_start_mode(
    data_dir: &Path,
    pid: u32,
    port: u16,
    current_started_at_ms: Option<u64>,
) -> Option<String> {
    let content = fs::read_to_string(data_dir.join("runtime.json")).ok()?;
    let recorded: RecordedRuntimeOwnership = serde_json::from_str(&content).ok()?;
    if recorded.pid != pid || recorded.port != port {
        return None;
    }
    if matches!(
        bifrost_core::start_times_match(recorded.started_at_ms, current_started_at_ms),
        bifrost_core::StartTimeMatch::Mismatch { .. }
    ) {
        return None;
    }
    recorded
        .start_mode
        .map(|mode| mode.trim().to_ascii_lowercase())
        .filter(|mode| !mode.is_empty())
}

fn resolve_core_desktop_ownership(
    desktop_core_env: bool,
    detached_daemon_env: bool,
    recorded_start_mode: Option<&str>,
) -> bool {
    if detached_daemon_env {
        if desktop_core_env {
            warn!("[SYSTEM] ignoring leaked BIFROST_DESKTOP_CORE=1 inside detached daemon child");
        }
        return false;
    }
    match recorded_start_mode {
        Some("desktop") => true,
        Some("daemon" | "foreground") => {
            if desktop_core_env {
                warn!(
                    recorded_start_mode = recorded_start_mode.unwrap_or_default(),
                    "[SYSTEM] BIFROST_DESKTOP_CORE=1 drifted from runtime.json; treating core as CLI-owned"
                );
            }
            false
        }
        _ => desktop_core_env,
    }
}

fn current_core_is_desktop_owned(data_dir: &Path, pid: u32, port: u16) -> bool {
    let recorded_start_mode = read_matching_runtime_start_mode(
        data_dir,
        pid,
        port,
        bifrost_core::current_process_start_time_ms(),
    );
    resolve_core_desktop_ownership(
        desktop_core_env_enabled(std::env::var_os(DESKTOP_CORE_ENV)),
        desktop_core_env_enabled(std::env::var_os(DETACHED_DAEMON_CHILD_ENV)),
        recorded_start_mode.as_deref(),
    )
}

fn desktop_core_env_enabled(value: Option<std::ffi::OsString>) -> bool {
    value
        .and_then(|value| value.into_string().ok())
        .is_some_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

fn effective_upgrade_channel(_requested: UpgradeChannel, desktop_core: bool) -> UpgradeChannel {
    if desktop_core {
        UpgradeChannel::Desktop
    } else {
        UpgradeChannel::Cli
    }
}

fn validate_upgrade_request_channel(
    requested: UpgradeChannel,
    orchestrator: UpgradeChannel,
    desktop_origin: Option<DesktopUpgradeOriginKind>,
) -> Result<(), &'static str> {
    if orchestrator == UpgradeChannel::Desktop
        && (requested != UpgradeChannel::Desktop || desktop_origin.is_none())
    {
        return Err("A desktop-owned core must be upgraded from the Bifrost desktop app");
    }
    Ok(())
}

fn validated_desktop_upgrade_origin(
    data_dir: &Path,
    requested: UpgradeChannel,
    token: Option<&str>,
) -> Option<DesktopUpgradeOriginKind> {
    if requested != UpgradeChannel::Desktop {
        return None;
    }
    token.and_then(|token| consume_desktop_upgrade_origin_token_kind(data_dir, token))
}

#[cfg(test)]
fn validated_webview_upgrade_origin(
    data_dir: &Path,
    requested: UpgradeChannel,
    token: Option<&str>,
) -> bool {
    validated_desktop_upgrade_origin(data_dir, requested, token)
        == Some(DesktopUpgradeOriginKind::Webview)
}

fn upgrade_request_plan(
    query: Option<&str>,
    desktop_core: bool,
    pid: u32,
    port: u16,
) -> (UpgradeChannel, UpgradeChannel, Option<(u32, u16)>) {
    let requested = parse_upgrade_channel(query);
    let orchestrator = effective_upgrade_channel(requested, desktop_core);
    let running_proxy = (orchestrator == UpgradeChannel::Cli).then_some((pid, port));
    (requested, orchestrator, running_proxy)
}

fn resolve_detached_upgrade_program(
    current_exe: &Path,
    is_windows: bool,
    is_macos: bool,
    detached_desktop: bool,
) -> std::io::Result<(PathBuf, Option<PathBuf>)> {
    if !detached_desktop {
        return Ok((current_exe.to_path_buf(), None));
    }
    if is_windows {
        // On Windows, a bundled sidecar executable running inside the Desktop
        // install directory locks that directory against MSI/EXE replacement.
        // Copy it to a temporary detached path before spawning the updater.
        // Avoid treating `bifrost.exe` itself as legacy `Bifrost.exe` on
        // case-insensitive filesystems.
        let exe_parent = current_exe.parent();
        let desktop_install_dir = current_exe.ancestors().skip(1).find(|ancestor| {
            ancestor.join("bifrost-desktop.exe").is_file()
                || (Some(*ancestor) != exe_parent && ancestor.join("Bifrost.exe").is_file())
        });
        let Some(install_dir) = desktop_install_dir else {
            return Ok((current_exe.to_path_buf(), None));
        };
        let staged = std::env::temp_dir().join(format!(
            "bifrost-detached-updater-{}.exe",
            uuid::Uuid::new_v4().simple()
        ));
        fs::copy(current_exe, &staged)?;
        return Ok((staged, Some(install_dir.to_path_buf())));
    }
    if is_macos {
        // On macOS, a bundled sidecar executing from inside `Bifrost.app`
        // would both run inside the bundle being replaced and appear in bundle
        // process scans during shutdown. Stage a detached copy outside the
        // `.app` bundle and forward the bundle's parent directory so custom
        // install locations (e.g. `~/Applications`) are preserved.
        let app_bundle = current_exe.ancestors().skip(1).find(|ancestor| {
            ancestor
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
                && ancestor.join("Contents").is_dir()
        });
        let Some(bundle) = app_bundle else {
            return Ok((current_exe.to_path_buf(), None));
        };
        let staged = std::env::temp_dir().join(format!(
            "bifrost-detached-updater-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::copy(current_exe, &staged)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755));
        }
        return Ok((staged, bundle.parent().map(Path::to_path_buf)));
    }
    Ok((current_exe.to_path_buf(), None))
}

fn spawn_upgrade_process(
    data_dir: &Path,
    channel: UpgradeChannel,
    target_version: Option<&str>,
    running_proxy: Option<(u32, u16)>,
    app_dir: Option<&Path>,
    desktop_origin: Option<DesktopUpgradeOriginKind>,
) -> std::io::Result<()> {
    let detached_desktop = channel == UpgradeChannel::Desktop
        && desktop_origin == Some(DesktopUpgradeOriginKind::DetachedCli);
    let current_exe = std::env::current_exe().unwrap_or_else(|_| "bifrost".into());
    let detached_exec_token = if detached_desktop {
        Some(issue_detached_upgrade_exec_token(data_dir)?)
    } else {
        None
    };
    let (program, inferred_app_dir) = resolve_detached_upgrade_program(
        &current_exe,
        cfg!(windows),
        cfg!(target_os = "macos"),
        detached_desktop,
    )?;
    let effective_app_dir = app_dir.or(inferred_app_dir.as_deref());

    let mut command = Command::new(&program);
    command
        .args(upgrade_process_args(
            channel,
            target_version,
            running_proxy,
            effective_app_dir,
        ))
        .env_remove(EXTERNAL_CLI_WORKER_ENV)
        .env_remove(DESKTOP_CORE_ENV)
        .env_remove(DESKTOP_STARTUP_SESSION_ENV);
    for (key, value) in
        upgrade_process_environment(channel, desktop_origin, detached_exec_token.as_deref())
    {
        command.env(key, value);
    }
    command
        .stdin(Stdio::null())
        .stdout(upgrade_log_stdio())
        .stderr(upgrade_log_stdio());

    #[cfg(unix)]
    {
        // Start a brand-new session and process group so the updater is
        // completely detached from the caller's worker group and controlling
        // terminal, surviving both core shutdown and Desktop quit.
        // Do not combine with `.process_group(0)` because `setsid(2)` fails
        // with EPERM when the child is already a process-group leader.
        unsafe {
            command.pre_exec(|| {
                let _ = nix::unistd::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    let mut child = command.spawn()?;
    let child_pid = child.id();
    tracing::info!(
        target: "bifrost_admin::system",
        child_pid,
        program = %program.display(),
        channel = ?channel,
        desktop_origin = ?desktop_origin,
        target_version = target_version.unwrap_or("latest"),
        "spawned background self-update subprocess"
    );
    thread::spawn(move || match child.wait() {
        Ok(status) => tracing::info!(
            target: "bifrost_admin::system",
            child_pid,
            status = %status,
            "background self-update subprocess exited"
        ),
        Err(error) => tracing::warn!(
            target: "bifrost_admin::system",
            child_pid,
            error = %error,
            "failed to reap background self-update subprocess"
        ),
    });
    Ok(())
}

fn upgrade_process_environment(
    channel: UpgradeChannel,
    desktop_origin: Option<DesktopUpgradeOriginKind>,
    detached_exec_token: Option<&str>,
) -> Vec<(&'static str, String)> {
    let mut environment = Vec::new();
    let webview_origin = desktop_origin == Some(DesktopUpgradeOriginKind::Webview);
    if webview_origin {
        // Preserve the initiating surface independently from runtime owner.
        // A CLI-owned core can still be controlled by the desktop WebView.
        environment.push((WEBVIEW_UPGRADE_ORIGIN_ENV, "1".to_string()));
    }
    if channel == UpgradeChannel::Desktop {
        if desktop_origin == Some(DesktopUpgradeOriginKind::DetachedCli) {
            // Delegated from a local CLI/worker without an active WebView poll
            // loop: let the detached updater itself shut down, replace, and
            // relaunch Desktop reliably.
            environment.push((DETACHED_DESKTOP_UPGRADE_ENV, "1".to_string()));
            if let Some(token) = detached_exec_token {
                environment.push((DETACHED_UPGRADE_EXEC_TOKEN_ENV, token.to_string()));
            }
        } else {
            // WebView-initiated App-owned upgrade hands the final restart off
            // to the Tauri shell once files are staged/replaced.
            environment.push((DESKTOP_UPGRADE_HANDOFF_ENV, "1".to_string()));
        }
    }
    environment
}

fn upgrade_process_args(
    channel: UpgradeChannel,
    target_version: Option<&str>,
    running_proxy: Option<(u32, u16)>,
    app_dir: Option<&Path>,
) -> Vec<String> {
    let mut args = Vec::new();
    match channel {
        UpgradeChannel::Cli => {
            args.push("self-update".to_string());
            if let Some(target) = target_version {
                args.push("--target".to_string());
                args.push(target.to_string());
            }
            args.push("--source".to_string());
            args.push("admin".to_string());
            if let Some((pid, port)) = running_proxy {
                args.push("--running-proxy-pid".to_string());
                args.push(pid.to_string());
                args.push("--running-proxy-port".to_string());
                args.push(port.to_string());
            }
        }
        UpgradeChannel::Desktop => {
            args.push("app".to_string());
            args.push("upgrade".to_string());
            if let Some(target) = target_version {
                args.push("--version".to_string());
                args.push(target.to_string());
            }
            args.push("--source".to_string());
            args.push("desktop".to_string());
            if let Some(app_dir) = app_dir {
                args.push("--app-dir".to_string());
                args.push(app_dir.to_string_lossy().into_owned());
            }
            args.push("-y".to_string());
        }
    }
    args
}

fn upgrade_log_stdio() -> Stdio {
    let log_dir = data_dir().join("logs");
    if std::fs::create_dir_all(&log_dir).is_ok() {
        let log_path = log_dir.join("upgrade-background.log");
        if let Ok(file) = OpenOptions::new().create(true).append(true).open(log_path) {
            return Stdio::from(file);
        }
    }
    Stdio::null()
}

#[cfg(test)]
mod tests;
