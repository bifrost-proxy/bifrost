mod system_intent;
use system_intent::*;

use std::time::Duration;

use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::time::sleep;

use super::{
    error_response, json_response, json_response_with_status, method_not_allowed, BoxBody,
};
use crate::state::{SharedAdminState, SharedSystemProxyManager};
use bifrost_core::ShellProxyManager;
use bifrost_core::SystemProxyManager;
use bifrost_storage::{
    NewSystemProxyConfig as SystemProxyConfig, SystemProxyConfigUpdate, SystemProxyRecoveryMode,
};

#[derive(Debug, Serialize)]
struct SystemProxyStatus {
    supported: bool,
    /// Current OS system proxy state.
    enabled: bool,
    host: String,
    port: u16,
    bypass: String,
    managed_by_bifrost: bool,
    /// User's persisted Bifrost preference. Cleanup recovery must not mutate it.
    configured_enabled: bool,
    configured_bypass: String,
    recovery_mode: SystemProxyRecoveryMode,
    recovery_grace_secs: u64,
}

impl SystemProxyStatus {
    fn from_proxy(proxy: bifrost_core::ProxyBackup, managed_by_bifrost: bool) -> Self {
        Self {
            supported: true,
            enabled: proxy.enable,
            host: proxy.host,
            port: proxy.port,
            bypass: proxy.bypass,
            managed_by_bifrost,
            configured_enabled: false,
            configured_bypass: String::new(),
            recovery_mode: SystemProxyRecoveryMode::default(),
            recovery_grace_secs: bifrost_storage::MAX_SYSTEM_PROXY_RECOVERY_GRACE_SECS,
        }
    }

    fn unsupported(config: &SystemProxyConfig) -> Self {
        Self {
            supported: false,
            enabled: false,
            host: String::new(),
            port: 0,
            bypass: String::new(),
            managed_by_bifrost: false,
            configured_enabled: config.enabled,
            configured_bypass: config.bypass.clone(),
            recovery_mode: config.recovery_mode,
            recovery_grace_secs: config.recovery_grace_secs,
        }
    }

    fn apply_config(&mut self, config: &SystemProxyConfig) {
        self.configured_enabled = config.enabled;
        self.configured_bypass = config.bypass.clone();
        self.recovery_mode = config.recovery_mode;
        self.recovery_grace_secs = config.recovery_grace_secs;
    }
}

#[derive(Serialize)]
struct SystemProxySupportStatus {
    supported: bool,
    platform: String,
}

#[derive(Serialize)]
struct SystemProxyLaunchdApiStatus {
    supported: bool,
    installed: bool,
    loaded: bool,
    label: String,
    plist_path: String,
    program: Option<String>,
    data_dir: Option<String>,
    installed_version: Option<String>,
    installed_mode: Option<bifrost_core::SystemProxyLaunchdMode>,
    current_version: String,
    needs_upgrade: bool,
    needs_upgrade_reason: Option<String>,
    message: Option<String>,
}

impl From<bifrost_core::SystemProxyLaunchdStatus> for SystemProxyLaunchdApiStatus {
    fn from(status: bifrost_core::SystemProxyLaunchdStatus) -> Self {
        Self {
            supported: status.supported,
            installed: status.installed,
            loaded: status.loaded,
            label: status.label,
            plist_path: status.plist_path.display().to_string(),
            program: status.program.map(|path| path.display().to_string()),
            data_dir: status.data_dir.map(|path| path.display().to_string()),
            installed_version: status.installed_version,
            installed_mode: status.installed_mode,
            current_version: status.current_version,
            needs_upgrade: status.needs_upgrade,
            needs_upgrade_reason: status.needs_upgrade_reason,
            message: status.message,
        }
    }
}

#[derive(Serialize)]
struct CliProxyStatus {
    enabled: bool,
    shell: String,
    config_files: Vec<String>,
    proxy_url: String,
}

#[derive(Deserialize)]
struct SetSystemProxyRequest {
    enabled: bool,
    bypass: Option<String>,
    recovery_mode: Option<SystemProxyRecoveryMode>,
    recovery_grace_secs: Option<u64>,
}

#[derive(Deserialize)]
struct SetSystemProxyLaunchdRequest {
    enabled: bool,
}

#[derive(Serialize)]
struct ProxyAddressInfo {
    port: u16,
    local_ips: Vec<String>,
    addresses: Vec<ProxyAddress>,
}

#[derive(Serialize)]
struct ProxyAddress {
    ip: String,
    address: String,
    qrcode_url: String,
    is_preferred: bool,
}

const SYSTEM_PROXY_VERIFY_DELAYS_MS: [u64; 4] = [200, 400, 800, 1600];
#[cfg(target_os = "macos")]
const SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL_ENV: &str =
    "BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL";

pub async fn handle_proxy(
    req: Request<Incoming>,
    state: SharedAdminState,
    path: &str,
) -> Response<BoxBody> {
    let method = req.method().clone();

    match path {
        "/api/proxy/system" | "/api/proxy/system/" => match method {
            Method::GET => get_system_proxy_status(state).await,
            Method::PUT => set_system_proxy(req, state).await,
            _ => method_not_allowed(),
        },
        "/api/proxy/cli" | "/api/proxy/cli/" => match method {
            Method::GET => get_cli_proxy_status(state).await,
            _ => method_not_allowed(),
        },
        "/api/proxy/system/support" => match method {
            Method::GET => get_system_proxy_support().await,
            _ => method_not_allowed(),
        },
        "/api/proxy/system/launchd" | "/api/proxy/system/launchd/" => match method {
            Method::GET => get_system_proxy_launchd_status(state).await,
            Method::PUT => set_system_proxy_launchd(req, state).await,
            _ => method_not_allowed(),
        },
        "/api/proxy/address" | "/api/proxy/address/" => match method {
            Method::GET => get_proxy_address_info(state).await,
            _ => method_not_allowed(),
        },
        _ => error_response(StatusCode::NOT_FOUND, "Not Found"),
    }
}

async fn get_cli_proxy_status(state: SharedAdminState) -> Response<BoxBody> {
    let Some(ref config_manager) = state.config_manager else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Config manager not available",
        );
    };

    let data_dir = config_manager.data_dir().to_path_buf();
    let manager = ShellProxyManager::new(data_dir);
    let status = manager.status();

    let resp = CliProxyStatus {
        enabled: status.has_persistent_config,
        shell: status.shell_type.as_str().to_string(),
        config_files: status
            .config_paths
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
        proxy_url: format!("http://127.0.0.1:{}", state.port()),
    };
    json_response(&resp)
}

async fn get_system_proxy_status(state: SharedAdminState) -> Response<BoxBody> {
    let config = current_system_proxy_config(&state).await;
    if !SystemProxyManager::is_supported() {
        return json_response(&SystemProxyStatus::unsupported(&config));
    }

    get_supported_system_proxy_status(state.system_proxy_manager.clone(), config).await
}

async fn get_supported_system_proxy_status(
    manager: Option<SharedSystemProxyManager>,
    config: SystemProxyConfig,
) -> Response<BoxBody> {
    let result =
        run_system_proxy_worker("status", move || load_current_system_proxy_status(manager)).await;
    system_proxy_status_response(result, &config)
}

async fn run_system_proxy_worker<T, F>(operation: &'static str, worker: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(worker)
        .await
        .map_err(|error| format!("System proxy {operation} worker failed: {error}"))?
}

#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
struct SystemProxyOperation {
    state: SharedAdminState,
    enabled: bool,
    bypass: String,
    intent_revision: u64,
}

async fn run_system_proxy_operation(operation: SystemProxyOperation) -> Result<(), String> {
    run_system_proxy_worker("operation", move || apply_system_proxy_blocking(operation)).await
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn load_current_system_proxy_status(
    manager: Option<SharedSystemProxyManager>,
) -> Result<(bifrost_core::ProxyBackup, bool), String> {
    let proxy = SystemProxyManager::get_current()
        .map_err(|error| format!("Failed to get system proxy: {error}"))?;
    let managed_by_bifrost = manager
        .as_ref()
        .map(|manager| manager.blocking_read().is_current_managed(&proxy))
        .unwrap_or(false);
    Ok((proxy, managed_by_bifrost))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn load_current_system_proxy_status(
    _manager: Option<SharedSystemProxyManager>,
) -> Result<(bifrost_core::ProxyBackup, bool), String> {
    Err("Failed to get system proxy: unsupported platform".to_string())
}

fn system_proxy_status_response(
    result: Result<(bifrost_core::ProxyBackup, bool), String>,
    config: &SystemProxyConfig,
) -> Response<BoxBody> {
    match result {
        Ok((proxy, managed_by_bifrost)) => {
            let mut status = SystemProxyStatus::from_proxy(proxy, managed_by_bifrost);
            status.apply_config(config);
            json_response(&status)
        }
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn apply_system_proxy_blocking(operation: SystemProxyOperation) -> Result<(), String> {
    let enabled = operation.enabled;
    let bypass = operation.bypass.clone();
    let state = operation.state.clone();
    let revision = operation.intent_revision;
    let host = "127.0.0.1";
    apply_system_proxy_operation_locked(operation, move |manager, target_port| {
        // Core invokes this predicate after acquiring its cross-process OS
        // writer lock, including each GUI retry. The local manager lock alone
        // cannot fence a request that waited behind a different process.
        let accepted =
            || accepted_system_proxy_intent_is_current(&state, revision, enabled, target_port);
        let generation = if enabled {
            None
        } else {
            manager
                .read_managed_ownership()
                .map_err(|error| error.to_string())?
                .filter(|owner| {
                    !owner.generation.is_empty() && owner.target.target_matches(host, target_port)
                })
                .map(|owner| owner.generation)
        };
        let result = if enabled {
            manager.enable_guarded(host, target_port, Some(&bypass), accepted)
        } else if let Some(generation) = generation.as_deref() {
            #[cfg(target_os = "macos")]
            {
                manager.disable_managed_explicit_if_generation_guarded(generation, accepted)
            }
            #[cfg(target_os = "windows")]
            {
                manager.restore_managed_if_generation_guarded(generation, accepted)
            }
        } else {
            Ok(bifrost_core::GuardedSystemProxyTransition::NotManaged)
        };

        let result = match result {
            Err(error) if error.to_string().contains("RequiresAdmin") => {
                tracing::info!("Permission denied, trying guarded GUI authorization...");
                #[cfg(target_os = "macos")]
                {
                    if enabled {
                        manager.enable_with_gui_auth_guarded(
                            host,
                            target_port,
                            Some(&bypass),
                            accepted,
                        )
                    } else if let Some(generation) = generation.as_deref() {
                        manager.disable_managed_explicit_if_generation_with_gui_auth_guarded(
                            generation, accepted,
                        )
                    } else {
                        Ok(bifrost_core::GuardedSystemProxyTransition::NotManaged)
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    Err(error)
                }
            }
            result => result,
        };
        finalize_system_proxy_transition(enabled, result, || manager.read_managed_ownership())
    })
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn finalize_system_proxy_transition(
    enabled: bool,
    result: bifrost_core::Result<bifrost_core::GuardedSystemProxyTransition>,
    read_ownership: impl FnOnce() -> bifrost_core::Result<
        Option<bifrost_core::ManagedSystemProxyOwnership>,
    >,
) -> Result<(), String> {
    match result {
        Ok(
            bifrost_core::GuardedSystemProxyTransition::Applied
            | bifrost_core::GuardedSystemProxyTransition::AlreadyInState,
        ) => Ok(()),
        Ok(bifrost_core::GuardedSystemProxyTransition::NotManaged) if !enabled => Ok(()),
        Ok(_) => Err(
            "System proxy request was superseded or ownership changed before OS mutation"
                .to_string(),
        ),
        Err(error)
            if !enabled
                && error.is_incomplete_system_proxy_restore()
                && matches!(read_ownership(), Ok(None)) =>
        {
            let message = "System proxy routing disabled with incomplete dormant endpoint restoration; original snapshots retained";
            tracing::warn!(%error, "{message}");
            Ok(())
        }
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn apply_system_proxy_blocking(_operation: SystemProxyOperation) -> Result<(), String> {
    Err("System proxy is not supported on this platform".to_string())
}

fn read_system_proxy_status_blocking(
    expected_host: &str,
    expected_port: u16,
) -> Result<SystemProxyStatus, String> {
    if !SystemProxyManager::is_supported() {
        return Ok(SystemProxyStatus::unsupported(&SystemProxyConfig::default()));
    }

    let proxy = SystemProxyManager::get_current()
        .map_err(|e| format!("Failed to get system proxy: {}", e))?;

    let managed_by_bifrost = proxy.target_matches(expected_host, expected_port)
        || SystemProxyManager::any_service_proxy_matches(expected_host, expected_port)
            .unwrap_or_else(|error| {
                tracing::warn!(
                    error = %error,
                    expected_host = %expected_host,
                    expected_port,
                    "Failed to inspect all services for Admin system proxy status"
                );
                false
            });
    Ok(SystemProxyStatus::from_proxy(proxy, managed_by_bifrost))
}

async fn read_system_proxy_status(
    expected_host: &str,
    expected_port: u16,
) -> Result<SystemProxyStatus, String> {
    let expected_host = expected_host.to_string();
    tokio::task::spawn_blocking(move || {
        read_system_proxy_status_blocking(&expected_host, expected_port)
    })
    .await
    .map_err(|error| format!("System proxy verification worker failed: {error}"))?
}

fn matches_expected_system_proxy(
    status: &SystemProxyStatus,
    expected_enabled: bool,
    expected_host: &str,
    expected_port: u16,
) -> bool {
    if expected_enabled {
        return status.enabled && status.host == expected_host && status.port == expected_port;
    }

    !status.enabled || !status.managed_by_bifrost
}

async fn set_system_proxy(req: Request<Incoming>, state: SharedAdminState) -> Response<BoxBody> {
    use http_body_util::BodyExt;

    if !SystemProxyManager::is_supported() {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "System proxy is not supported on this platform",
        );
    }

    let body = match req.collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("Failed to read body: {}", e),
            )
        }
    };

    let request: SetSystemProxyRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, &format!("Invalid JSON: {}", e)),
    };

    // Keep the serialized mutation alive if the HTTP caller disconnects while
    // the blocking OS worker is still running.
    match tokio::spawn(async move {
        apply_system_proxy_intent_with(
            state,
            request,
            run_system_proxy_operation,
            |enabled, port| async move {
                wait_for_system_proxy_status(enabled, "127.0.0.1", port).await
            },
            |state, status| {
                if status.enabled && status.managed_by_bifrost {
                    start_system_proxy_lifecycle_helper_after_runtime_enable(state);
                    if let Some(config_manager) = &state.config_manager {
                        spawn_system_proxy_launchd_install_task_from_config(config_manager);
                    }
                } else {
                    keep_proxy_lifecycle_helper_after_runtime_system_proxy_disable(state);
                }
            },
        )
        .await
    })
    .await
    {
        Ok(response) => response,
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("System proxy update worker failed: {error}"),
        ),
    }
}

async fn current_system_proxy_config(state: &SharedAdminState) -> SystemProxyConfig {
    if let Some(config_manager) = &state.config_manager {
        let data_dir = config_manager.data_dir().to_path_buf();
        match run_system_proxy_worker("intent read", move || {
            bifrost_storage::read_persisted_system_proxy_config(&data_dir)
                .map_err(|error| error.to_string())
        })
        .await
        {
            Ok(config) => return config,
            Err(error) => {
                tracing::warn!(%error, "Unable to read latest system proxy intent; using last known config")
            }
        }
        return config_manager.config().await.system_proxy;
    }

    SystemProxyConfig::default()
}

async fn get_system_proxy_support() -> Response<BoxBody> {
    let status = SystemProxySupportStatus {
        supported: SystemProxyManager::is_supported(),
        platform: get_platform_name(),
    };
    json_response(&status)
}

async fn get_system_proxy_launchd_status(state: SharedAdminState) -> Response<BoxBody> {
    let Some(config_manager) = &state.config_manager else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "Config manager not available",
        );
    };
    let config = match bifrost_core::SystemProxyLaunchdConfig::new(
        None,
        None,
        config_manager.data_dir().to_path_buf(),
        None,
    ) {
        Ok(config) => config,
        Err(error) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!(
                    "Failed to prepare system proxy LaunchDaemon config: {}",
                    error
                ),
            );
        }
    };
    match bifrost_core::launchd_status_for_config(&config) {
        Ok(status) => json_response(&SystemProxyLaunchdApiStatus::from(status)),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to get system proxy LaunchDaemon status: {}", error),
        ),
    }
}

async fn set_system_proxy_launchd(
    req: Request<Incoming>,
    state: SharedAdminState,
) -> Response<BoxBody> {
    use http_body_util::BodyExt;

    let body = match req.collect().await {
        Ok(b) => b.to_bytes(),
        Err(e) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("Failed to read body: {}", e),
            )
        }
    };

    let request: SetSystemProxyLaunchdRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return error_response(StatusCode::BAD_REQUEST, &format!("Invalid JSON: {}", e)),
    };

    let result = if request.enabled {
        install_system_proxy_launchd_from_state(&state)
    } else {
        match bifrost_core::uninstall_launchd_cleanup(None, None) {
            Ok(status) => Ok(status),
            Err(error) if error.to_string().contains("RequiresAdmin") => {
                bifrost_core::uninstall_launchd_cleanup_with_gui_auth(None, None, None)
            }
            Err(error) => Err(error),
        }
    };

    match result {
        Ok(status) => json_response(&SystemProxyLaunchdApiStatus::from(status)),
        Err(error) if error.to_string().contains("RequiresAdmin") => {
            #[derive(Serialize)]
            struct AdminError {
                error: &'static str,
                message: String,
                suggested_command: Option<String>,
            }
            let suggested_command = if request.enabled {
                suggested_launchd_install_command(&state)
            } else {
                std::env::current_exe()
                    .ok()
                    .map(|exe| format!("sudo {} system-proxy launchd uninstall", exe.display()))
            };
            json_response_with_status(
                StatusCode::FORBIDDEN,
                &AdminError {
                    error: "requires_admin",
                    message: "Installing or uninstalling the macOS system proxy cleanup LaunchDaemon requires administrator privileges.".to_string(),
                    suggested_command,
                },
            )
        }
        Err(error) if error.to_string().contains("UserCancelled") => {
            #[derive(Serialize)]
            struct UserCancelledError {
                error: &'static str,
                message: &'static str,
            }
            json_response_with_status(
                StatusCode::FORBIDDEN,
                &UserCancelledError {
                    error: "user_cancelled",
                    message: "Authorization was cancelled by user.",
                },
            )
        }
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to update system proxy LaunchDaemon: {}", error),
        ),
    }
}

fn install_system_proxy_launchd_from_state(
    state: &SharedAdminState,
) -> bifrost_core::Result<bifrost_core::SystemProxyLaunchdStatus> {
    let Some(config_manager) = &state.config_manager else {
        return Err(bifrost_core::BifrostError::Config(
            "Config manager not available".to_string(),
        ));
    };
    let config = bifrost_core::SystemProxyLaunchdConfig::new(
        None,
        None,
        config_manager.data_dir().to_path_buf(),
        None,
    )?;
    match bifrost_core::install_launchd_cleanup(&config) {
        Ok(status) => Ok(status),
        Err(error) if error.to_string().contains("RequiresAdmin") => {
            bifrost_core::install_launchd_cleanup_with_gui_auth(&config)
        }
        Err(error) => Err(error),
    }
}

fn suggested_launchd_install_command(state: &SharedAdminState) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let data_dir = state.config_manager.as_ref()?.data_dir();
    Some(format!(
        "sudo {} system-proxy launchd install --data-dir {} --program {}",
        exe.display(),
        data_dir.display(),
        exe.display()
    ))
}

#[cfg(any(target_os = "macos", test))]
fn system_proxy_launchd_needs_auto_install(
    installed: bool,
    loaded: bool,
    needs_upgrade: bool,
) -> bool {
    !installed || !loaded || needs_upgrade
}

fn start_system_proxy_lifecycle_helper_after_runtime_enable(state: &SharedAdminState) {
    if let Some(helper) = &state.system_proxy_lifecycle_helper {
        helper.ensure_started_after_admin_api_enable();
    } else {
        tracing::warn!(
            target: "bifrost_admin::proxy",
            "system proxy enabled through Admin API without lifecycle helper state"
        );
    }
}

fn keep_proxy_lifecycle_helper_after_runtime_system_proxy_disable(state: &SharedAdminState) {
    keep_proxy_lifecycle_helper_if_cli_proxy_managed(
        state,
        bifrost_core::CliProxyEnvironmentManager::has_any_managed(),
    );
}

fn keep_proxy_lifecycle_helper_if_cli_proxy_managed(
    state: &SharedAdminState,
    cli_proxy_managed: bool,
) {
    if cli_proxy_managed {
        if let Some(helper) = &state.system_proxy_lifecycle_helper {
            helper.ensure_started_after_cli_proxy_enable();
        }
    }
}

#[cfg(target_os = "macos")]
fn spawn_system_proxy_launchd_install_task_from_config(
    config_manager: &bifrost_storage::ConfigManager,
) {
    if std::env::var(SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL_ENV)
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        tracing::info!(
            target: "bifrost_admin::proxy",
            env = SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL_ENV,
            "system proxy LaunchDaemon cleanup install disabled by environment"
        );
        return;
    }

    let config = match bifrost_core::SystemProxyLaunchdConfig::new(
        None,
        None,
        config_manager.data_dir().to_path_buf(),
        None,
    ) {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(
                target: "bifrost_admin::proxy",
                error = %error,
                "failed to prepare system proxy LaunchDaemon cleanup install after system proxy enable"
            );
            return;
        }
    };

    let status = match bifrost_core::launchd_status_for_config(&config) {
        Ok(status) => status,
        Err(error) => {
            tracing::warn!(
                target: "bifrost_admin::proxy",
                error = %error,
                "failed to inspect system proxy LaunchDaemon cleanup status after system proxy enable"
            );
            return;
        }
    };

    if !system_proxy_launchd_needs_auto_install(
        status.installed,
        status.loaded,
        status.needs_upgrade,
    ) {
        tracing::info!(
            target: "bifrost_admin::proxy",
            installed_version = status.installed_version.as_deref().unwrap_or(""),
            current_version = status.current_version,
            installed_mode = ?status.installed_mode,
            "system proxy LaunchDaemon cleanup already installed and current after system proxy enable"
        );
        return;
    }

    tracing::warn!(
        target: "bifrost_admin::proxy",
        installed = status.installed,
        loaded = status.loaded,
        needs_upgrade = status.needs_upgrade,
        needs_upgrade_reason = status.needs_upgrade_reason.as_deref().unwrap_or(""),
        "system proxy LaunchDaemon cleanup is not ready after system proxy enable; reboot-time cleanup is unavailable until authorization install succeeds"
    );
    std::thread::spawn(move || {
        tracing::info!(
            target: "bifrost_admin::proxy",
            installed = status.installed,
            loaded = status.loaded,
            needs_upgrade = status.needs_upgrade,
            needs_upgrade_reason = status.needs_upgrade_reason.as_deref().unwrap_or(""),
            "system proxy LaunchDaemon cleanup install starting asynchronously after system proxy enable"
        );
        match bifrost_core::install_launchd_cleanup_with_gui_auth(&config) {
            Ok(status) => tracing::info!(
                target: "bifrost_admin::proxy",
                installed_version = status.installed_version.as_deref().unwrap_or(""),
                current_version = status.current_version,
                "system proxy LaunchDaemon cleanup installed asynchronously after system proxy enable"
            ),
            Err(error) if error.to_string().contains("UserCancelled") => tracing::warn!(
                target: "bifrost_admin::proxy",
                "system proxy LaunchDaemon cleanup install cancelled by user after system proxy enable; reboot-time cleanup remains unavailable"
            ),
            Err(error) => tracing::warn!(
                target: "bifrost_admin::proxy",
                error = %error,
                "system proxy LaunchDaemon cleanup install failed after system proxy enable; reboot-time cleanup remains unavailable"
            ),
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn spawn_system_proxy_launchd_install_task_from_config(
    _config_manager: &bifrost_storage::ConfigManager,
) {
}

fn get_platform_name() -> String {
    #[cfg(target_os = "macos")]
    {
        "macOS".to_string()
    }
    #[cfg(target_os = "windows")]
    {
        "Windows".to_string()
    }
    #[cfg(target_os = "linux")]
    {
        "Linux".to_string()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "Unknown".to_string()
    }
}

async fn get_proxy_address_info(state: SharedAdminState) -> Response<BoxBody> {
    let ip_infos = crate::network::get_local_ips();
    let port = state.port();

    let local_ips: Vec<String> = ip_infos.iter().map(|i| i.ip.clone()).collect();

    let addresses: Vec<ProxyAddress> = ip_infos
        .iter()
        .map(|info| ProxyAddress {
            ip: info.ip.clone(),
            address: format!("{}:{}", info.ip, port),
            qrcode_url: format!(
                "/_bifrost/public/proxy/qrcode?ip={}",
                urlencoding::encode(&info.ip)
            ),
            is_preferred: info.is_preferred,
        })
        .collect();

    let info = ProxyAddressInfo {
        port,
        local_ips,
        addresses,
    };

    json_response(&info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[test]
    fn disable_verification_accepts_external_proxy_left_enabled() {
        let status = SystemProxyStatus {
            supported: true,
            enabled: true,
            host: "127.0.0.1".to_string(),
            port: 6152,
            bypass: String::new(),
            managed_by_bifrost: false,
            configured_enabled: false,
            configured_bypass: String::new(),
            recovery_mode: SystemProxyRecoveryMode::default(),
            recovery_grace_secs: bifrost_storage::MAX_SYSTEM_PROXY_RECOVERY_GRACE_SECS,
        };

        assert!(matches_expected_system_proxy(
            &status,
            false,
            "127.0.0.1",
            8800
        ));
    }

    #[test]
    fn disable_verification_rejects_bifrost_proxy_still_enabled() {
        let status = SystemProxyStatus {
            supported: true,
            enabled: true,
            host: "127.0.0.1".to_string(),
            port: 8800,
            bypass: String::new(),
            managed_by_bifrost: true,
            configured_enabled: true,
            configured_bypass: String::new(),
            recovery_mode: SystemProxyRecoveryMode::default(),
            recovery_grace_secs: bifrost_storage::MAX_SYSTEM_PROXY_RECOVERY_GRACE_SECS,
        };

        assert!(!matches_expected_system_proxy(
            &status,
            false,
            "127.0.0.1",
            8800
        ));
    }

    #[test]
    fn launchd_auto_install_needed_when_missing_unloaded_or_stale() {
        assert!(system_proxy_launchd_needs_auto_install(false, false, false));
        assert!(system_proxy_launchd_needs_auto_install(true, false, false));
        assert!(system_proxy_launchd_needs_auto_install(true, true, true));
    }

    #[test]
    fn launchd_auto_install_skips_current_loaded_daemon() {
        assert!(!system_proxy_launchd_needs_auto_install(true, true, false));
    }

    #[test]
    fn system_proxy_status_unsupported_uses_config_preferences() {
        let cfg = SystemProxyConfig {
            enabled: true,
            bypass: "example.com".to_string(),
            auto_enable: true,
            ..SystemProxyConfig::default()
        };
        let status = SystemProxyStatus::unsupported(&cfg);

        assert!(!status.supported);
        assert!(!status.enabled);
        assert_eq!(status.host, "");
        assert_eq!(status.port, 0);
        assert!(status.configured_enabled);
        assert_eq!(status.configured_bypass, "example.com");
    }

    #[tokio::test]
    async fn system_proxy_worker_preserves_results_and_reports_panics() {
        assert_eq!(
            run_system_proxy_worker("test", || Ok::<_, String>(42))
                .await
                .unwrap(),
            42
        );
        assert_eq!(
            run_system_proxy_worker("test", || Err::<(), _>("worker error".to_string()))
                .await
                .unwrap_err(),
            "worker error"
        );
        let panic_error =
            run_system_proxy_worker("test", || -> Result<(), String> { panic!("worker panic") })
                .await
                .unwrap_err();
        assert!(panic_error.starts_with("System proxy test worker failed:"));
    }

    #[tokio::test]
    async fn system_proxy_status_response_preserves_success_and_error_contracts() {
        let config = SystemProxyConfig {
            enabled: true,
            bypass: "configured.example".to_string(),
            auto_enable: false,
            ..SystemProxyConfig::default()
        };
        let success = system_proxy_status_response(
            Ok((
                bifrost_core::ProxyBackup {
                    enable: true,
                    host: "127.0.0.1".to_string(),
                    port: 9900,
                    bypass: "localhost".to_string(),
                },
                true,
            )),
            &config,
        );
        assert_eq!(success.status(), StatusCode::OK);
        let body = success.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["enabled"], true);
        assert_eq!(value["managed_by_bifrost"], true);
        assert_eq!(value["configured_enabled"], true);
        assert_eq!(value["configured_bypass"], "configured.example");

        let failure = system_proxy_status_response(Err("status failed".to_string()), &config);
        assert_eq!(failure.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = failure.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("status failed"));
    }

    #[tokio::test]
    async fn system_proxy_operation_errors_preserve_api_contracts() {
        for (message, status, marker) in [
            ("UserCancelled", StatusCode::FORBIDDEN, "user_cancelled"),
            ("RequiresAdmin", StatusCode::FORBIDDEN, "requires_admin"),
            (
                "operation failed",
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to set system proxy: operation failed",
            ),
        ] {
            let response = system_proxy_operation_error_response(message, None, None);
            assert_eq!(response.status(), status);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert!(String::from_utf8_lossy(&body).contains(marker));
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[tokio::test]
    async fn unsupported_platform_workers_return_errors_without_os_calls() {
        assert!(load_current_system_proxy_status(None)
            .unwrap_err()
            .contains("unsupported platform"));
        let manager = std::sync::Arc::new(tokio::sync::RwLock::new(SystemProxyManager::new(
            tempfile::tempdir().unwrap().path().to_path_buf(),
        )));
        let state = std::sync::Arc::new(
            crate::state::AdminState::new_for_test(
                18891,
                bifrost_storage::RulesStorage::with_dir(
                    tempfile::tempdir().unwrap().path().join("rules"),
                )
                .unwrap(),
            )
            .with_system_proxy_manager_shared(manager),
        );
        let operation = || SystemProxyOperation {
            state: state.clone(),
            enabled: true,
            bypass: "localhost".to_string(),
            intent_revision: 0,
        };
        assert!(apply_system_proxy_blocking(operation())
            .unwrap_err()
            .contains("not supported"));
        assert!(run_system_proxy_operation(operation())
            .await
            .unwrap_err()
            .contains("not supported"));

        let response = get_supported_system_proxy_status(None, SystemProxyConfig::default()).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

        let status = read_system_proxy_status("127.0.0.1", 9900).await.unwrap();
        assert!(!status.supported);
        let verified = wait_for_system_proxy_status(false, "127.0.0.1", 9900)
            .await
            .unwrap();
        assert!(!verified.supported);
        let retried = wait_for_system_proxy_status(true, "127.0.0.1", 9900)
            .await
            .unwrap_err();
        assert!(retried.message.contains("did not converge"));
        assert!(!retried.status.unwrap().supported);
    }

    #[test]
    fn keep_proxy_lifecycle_helper_after_disable_only_runs_when_cli_proxy_managed() {
        let dir = tempfile::tempdir().unwrap();
        let helper = std::sync::Arc::new(crate::state::SystemProxyLifecycleHelperState::new(
            dir.path().to_path_buf(),
            std::process::id(),
        ));
        let state = std::sync::Arc::new(
            crate::state::AdminState::new_for_test(
                18892,
                bifrost_storage::RulesStorage::with_dir(dir.path().join("rules")).unwrap(),
            )
            .with_system_proxy_lifecycle_helper_shared(helper),
        );

        keep_proxy_lifecycle_helper_if_cli_proxy_managed(&state, false);

        let previous = std::env::var_os("BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER");
        std::env::set_var("BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER", "1");
        keep_proxy_lifecycle_helper_if_cli_proxy_managed(&state, true);
        keep_proxy_lifecycle_helper_after_runtime_system_proxy_disable(&state);
        if let Some(value) = previous {
            std::env::set_var("BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER", value);
        } else {
            std::env::remove_var("BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER");
        }
    }
}
