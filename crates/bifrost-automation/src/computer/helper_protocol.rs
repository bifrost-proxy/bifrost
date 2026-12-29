use std::io::Write;
#[cfg(test)]
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::computer::image_meta::{ScreenshotFormat, ScreenshotOutput};
use crate::computer::macos_capture::is_helper_capture_fallback_allowed;
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::permissions::{require_permission_settings_url, PermissionState};

pub const CUA_HELPER_APP_NAME: &str = "Bifrost Computer Use.app";
pub const CUA_HELPER_EXECUTABLE_NAME: &str = "BifrostComputerUse";
pub const CUA_HELPER_BUNDLE_ID: &str = "com.bifrost.computer-use";
/// Explicit CUA Helper protocol/ABI version.
///
/// Bump this constant only when the Helper RPC interface or Helper-resident
/// capabilities change incompatibly so older Helpers cannot satisfy callers.
/// Routine Bifrost upgrades without Helper ABI changes reuse an existing
/// Helper with `protocol_version >= CUA_HELPER_PROTOCOL_VERSION` to preserve
/// macOS TCC grants (avoiding ad-hoc CDHash invalidation).
pub const CUA_HELPER_PROTOCOL_VERSION: u32 = 3;
/// Protocol version assumed for historical <=0.0.221 Helpers that predate the
/// `protocol_version` / `BifrostHelperProtocolVersion` fields.
pub const CUA_HELPER_LEGACY_PROTOCOL_VERSION: u32 = 1;
pub const CUA_HELPER_PROTOCOL_VERSION_PLIST_KEY: &str = "BifrostHelperProtocolVersion";

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const OVERLAY_READ_TIMEOUT: Duration = Duration::from_millis(300);
const CUA_READ_TIMEOUT: Duration = Duration::from_secs(15);
// A triple click can hold for 3 x 5s, then settle for another 10s.
// Preserve the normal transport budget on top of the operation itself.
pub(super) fn rpc_deadline(method: &str, params: &Value) -> Duration {
    if method != "cua.execute" {
        return CUA_READ_TIMEOUT;
    }
    let wait = params["args"]["wait_for_approval_ms"]
        .as_u64()
        .or_else(|| params["config"]["computer_use"]["approval_wait_timeout_ms"].as_u64())
        .unwrap_or_default()
        .min(60_000);
    CUA_READ_TIMEOUT + Duration::from_secs(25) + Duration::from_millis(wait)
}

const PERMISSION_READ_TIMEOUT: Duration = Duration::from_secs(30);

fn default_unknown_permission_state() -> PermissionState {
    PermissionState::Unknown
}

fn default_legacy_protocol_version() -> u32 {
    CUA_HELPER_LEGACY_PROTOCOL_VERSION
}

fn default_required_protocol_version() -> u32 {
    CUA_HELPER_PROTOCOL_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuaHelperEndpoint {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub bundle_id: String,
    #[serde(default = "default_legacy_protocol_version")]
    pub protocol_version: u32,
    pub accessibility_trusted: bool,
    pub screen_recording_granted: bool,
    #[serde(default = "default_unknown_permission_state")]
    pub automation_permission: PermissionState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuaHelperStatus {
    pub installed: bool,
    pub app_path: String,
    pub bundle_id: String,
    pub signed: bool,
    pub running: bool,
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(default = "default_required_protocol_version")]
    pub required_protocol_version: u32,
    #[serde(default)]
    pub upgrade_required: bool,
    pub accessibility_trusted: bool,
    pub screen_recording_granted: bool,
    #[serde(default = "default_unknown_permission_state")]
    pub automation_permission: PermissionState,
    pub overlay_available: bool,
    #[serde(default)]
    pub screencapturekit_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmost_app: Option<crate::computer::AppSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CuaHelperUpgradeAction {
    /// Installed/running helper already satisfies `CUA_HELPER_PROTOCOL_VERSION`;
    /// reused in place without modifying the bundle or macOS TCC grants.
    Reused(CuaHelperStatus),
    /// Existing helper protocol was older than `CUA_HELPER_PROTOCOL_VERSION`;
    /// refreshed/restarted a compatible helper bundle.
    Refreshed(CuaHelperStatus),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HelperCaptureRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_index: Option<usize>,
    #[serde(default)]
    pub all_displays: bool,
    #[serde(default)]
    pub format: ScreenshotFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub blocked_window_ids: Vec<u64>,
    #[serde(default)]
    pub blocked_apps: Vec<String>,
    #[serde(default)]
    pub strict_app_window: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperRpcRequest {
    pub token: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HelperRpcResponse {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HelperRpcResponse {
    pub fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(message.into()),
        }
    }
}

pub fn cua_helper_endpoint_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("cua-helper.json")
}

pub fn write_cua_helper_endpoint(data_dir: &Path, endpoint: &CuaHelperEndpoint) -> Result<PathBuf> {
    let path = cua_helper_endpoint_path(data_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let raw = serde_json::to_string_pretty(endpoint)?;
    std::fs::write(&path, raw)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(path)
}

pub fn read_cua_helper_endpoint(data_dir: &Path) -> Option<CuaHelperEndpoint> {
    let raw = std::fs::read_to_string(cua_helper_endpoint_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn remove_cua_helper_endpoint(data_dir: &Path) {
    let _ = std::fs::remove_file(cua_helper_endpoint_path(data_dir));
}

pub fn render_helper_info_plist(version: &str) -> String {
    let ver = version.trim();
    let ver = if ver.is_empty() { "0.0.0" } else { ver };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Bifrost Computer Use</string>
  <key>CFBundleExecutable</key>
  <string>{CUA_HELPER_EXECUTABLE_NAME}</string>
  <key>CFBundleIconFile</key>
  <string>bifrost.icns</string>
  <key>CFBundleIdentifier</key>
  <string>{CUA_HELPER_BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Bifrost Computer Use</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{ver}</string>
  <key>CFBundleVersion</key>
  <string>{ver}</string>
  <key>{CUA_HELPER_PROTOCOL_VERSION_PLIST_KEY}</key>
  <integer>{CUA_HELPER_PROTOCOL_VERSION}</integer>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSAccessibilityUsageDescription</key>
  <string>Bifrost Computer Use requires Accessibility permission to read UI structure and perform remote keyboard and mouse actions.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>Bifrost Computer Use requires Screen Recording permission to capture desktop and application window screenshots for remote sessions.</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>Bifrost Computer Use requires Automation permission to activate applications and coordinate window focus.</string>
</dict>
</plist>
"#
    )
}

pub fn is_valid_helper_bundle(app_path: &Path) -> bool {
    app_path
        .join("Contents")
        .join("MacOS")
        .join(CUA_HELPER_EXECUTABLE_NAME)
        .is_file()
        && app_path.join("Contents").join("Info.plist").is_file()
}

pub fn is_helper_bundle_signed(app_path: &Path) -> bool {
    app_path
        .join("Contents")
        .join("_CodeSignature")
        .join("CodeResources")
        .is_file()
}

fn bundled_helper_from_exe(exe: &Path) -> Option<PathBuf> {
    let mut cur = exe.parent();
    while let Some(dir) = cur {
        if dir.file_name().and_then(|n| n.to_str()) == Some("Contents") {
            let parent_is_app = dir
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".app"));
            if parent_is_app {
                return Some(dir.join("Helpers").join(CUA_HELPER_APP_NAME));
            }
        }
        cur = dir.parent();
    }
    None
}

/// Returns the single canonical runtime path for `Bifrost Computer Use.app` under `data_dir`.
/// Desktop-app embedded bundles (e.g. `/Applications/Bifrost.app/Contents/Helpers/...`) are
/// treated strictly as release template sources rather than runtime launch locations so DMG
/// replacements never churn the ad-hoc CDHash and invalidate macOS TCC grants.
pub fn managed_cua_helper_app_path(data_dir: &Path) -> PathBuf {
    data_dir.join("helpers").join(CUA_HELPER_APP_NAME)
}

/// Returns `true` when `app_path` is a structurally valid helper bundle whose ABI
/// `protocol_version` satisfies `required_protocol_version`.
pub fn is_helper_bundle_compatible(app_path: &Path, required_protocol_version: u32) -> bool {
    read_helper_bundle_protocol_version(app_path)
        .is_some_and(|version| version >= required_protocol_version)
}

pub fn cua_helper_search_paths(data_dir: &Path) -> Vec<PathBuf> {
    vec![managed_cua_helper_app_path(data_dir)]
}

pub(crate) fn parse_helper_protocol_version_from_plist(plist_xml: &str) -> u32 {
    let key_tag = format!("<key>{CUA_HELPER_PROTOCOL_VERSION_PLIST_KEY}</key>");
    let Some((_, after_key)) = plist_xml.split_once(&key_tag) else {
        return CUA_HELPER_LEGACY_PROTOCOL_VERSION;
    };
    let rest = after_key.trim_start();
    for (open, close) in [("<integer>", "</integer>"), ("<string>", "</string>")] {
        if let Some(after_open) = rest.strip_prefix(open) {
            if let Some((raw_value, _)) = after_open.split_once(close) {
                if let Ok(parsed) = raw_value.trim().parse::<u32>() {
                    if parsed > 0 {
                        return parsed;
                    }
                }
            }
            return CUA_HELPER_LEGACY_PROTOCOL_VERSION;
        }
    }
    CUA_HELPER_LEGACY_PROTOCOL_VERSION
}

/// Reads the helper ABI protocol version from a bundle's `Info.plist`.
/// Returns `None` if `app_path` is not a valid helper bundle, and defaults to
/// [`CUA_HELPER_LEGACY_PROTOCOL_VERSION`] (`1`) when the key is absent.
pub fn read_helper_bundle_protocol_version(app_path: &Path) -> Option<u32> {
    if !is_valid_helper_bundle(app_path) {
        return None;
    }
    let plist_path = app_path.join("Contents").join("Info.plist");
    match std::fs::read_to_string(&plist_path) {
        Ok(raw) => Some(parse_helper_protocol_version_from_plist(&raw)),
        Err(_) => Some(CUA_HELPER_LEGACY_PROTOCOL_VERSION),
    }
}

/// Extracts the helper ABI protocol version from a live `ping` RPC payload.
/// Missing or zero values from legacy <=0.0.221 helpers map to
/// [`CUA_HELPER_LEGACY_PROTOCOL_VERSION`] (`1`).
pub fn helper_ping_protocol_version(ping: &Value) -> u32 {
    ping.get("protocol_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(CUA_HELPER_LEGACY_PROTOCOL_VERSION)
}

pub(crate) fn parse_helper_bundle_short_version_from_plist(plist_xml: &str) -> Option<String> {
    let (_, after_key) = plist_xml.split_once("<key>CFBundleShortVersionString</key>")?;
    let rest = after_key.trim_start();
    let after_open = rest.strip_prefix("<string>")?;
    let (raw_value, _) = after_open.split_once("</string>")?;
    let trimmed = raw_value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Reads `CFBundleShortVersionString` from a helper bundle's `Info.plist`.
pub fn read_helper_bundle_short_version(app_path: &Path) -> Option<String> {
    if !is_valid_helper_bundle(app_path) {
        return None;
    }
    let plist_path = app_path.join("Contents").join("Info.plist");
    let raw = std::fs::read_to_string(&plist_path).ok()?;
    parse_helper_bundle_short_version_from_plist(&raw)
}

/// Parses a semantic version string such as `0.0.229`, `v0.0.229`, or `0.0.229-rc.1` into
/// `(major, minor, patch, is_stable)` so stable releases rank above pre-releases of the same triple.
pub(crate) fn parse_helper_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches('v').trim_start_matches('V');
    if trimmed.is_empty() {
        return None;
    }
    let (core, is_stable) = match trimmed.split_once(['-', '+']) {
        Some((c, _)) => (c, !trimmed.contains('-')),
        None => (trimmed, true),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = match parts.next() {
        Some(p) => p.parse::<u64>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, is_stable))
}

/// Returns `true` when `observed` is a valid semver strictly older than `target`.
/// Identical versions return `false` so repeated runs remain idempotent and preserve TCC grants.
pub fn is_helper_version_stale(observed: Option<&str>, target: &str) -> bool {
    let (Some(obs), Some(tgt)) = (
        observed.and_then(parse_helper_semver),
        parse_helper_semver(target),
    ) else {
        return false;
    };
    obs < tgt
}

/// Selects the first valid candidate whose `protocol_version >= required_protocol_version`
/// (preserving candidate priority and existing macOS TCC grants regardless of semver).
/// Only falls back to the highest-protocol legacy candidate when none satisfies the protocol.
pub fn find_installed_cua_helper_app_for_protocol_in(
    candidates: &[PathBuf],
    required_protocol_version: u32,
) -> Option<PathBuf> {
    let mut best_legacy: Option<(u32, &PathBuf)> = None;
    for candidate in candidates {
        let Some(proto) = read_helper_bundle_protocol_version(candidate) else {
            continue;
        };
        if proto >= required_protocol_version {
            return Some(candidate.clone());
        }
        if best_legacy.is_none_or(|(best_proto, _)| proto > best_proto) {
            best_legacy = Some((proto, candidate));
        }
    }
    best_legacy.map(|(_, path)| path.clone())
}

pub fn find_installed_cua_helper_app_in(candidates: &[PathBuf]) -> Option<PathBuf> {
    find_installed_cua_helper_app_for_protocol_in(candidates, CUA_HELPER_PROTOCOL_VERSION)
}

pub fn find_installed_cua_helper_app(data_dir: &Path) -> Option<PathBuf> {
    find_installed_cua_helper_app_in(&cua_helper_search_paths(data_dir))
}

#[cfg(target_os = "macos")]
fn codesign_helper_bundle(app_path: &Path) -> Result<()> {
    let identity = std::env::var("APPLE_SIGNING_IDENTITY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_string());

    let mut cmd = std::process::Command::new("codesign");
    cmd.args(["--force", "--deep", "--sign", &identity]);
    if identity != "-" {
        cmd.args(["--options", "runtime"]);
    }
    cmd.arg(app_path);

    let output = cmd.output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(AutomationError::ComputerUse(format!(
            "codesign failed for '{}': {}",
            app_path.display(),
            if stderr.is_empty() {
                output.status.to_string()
            } else {
                stderr
            }
        )));
    }
    Ok(())
}

// Release only from the current app bundle's embedded helper template (if any) or the
// standalone CLI binary itself. Never copy from an unrelated user-wide search path.
fn helper_install_source(exe: &Path) -> PathBuf {
    if exe.ends_with("Contents/Resources/resources/bin/bifrost") {
        if let Some(app) = bundled_helper_from_exe(exe) {
            if read_helper_bundle_protocol_version(&app)
                .is_some_and(|v| v >= CUA_HELPER_PROTOCOL_VERSION)
            {
                return app.join("Contents/MacOS").join(CUA_HELPER_EXECUTABLE_NAME);
            }
        }
    }
    // Standalone CLI distributions still implement the __cua-helper entry point.
    exe.to_owned()
}

pub fn install_cua_helper_app_in(
    data_dir: &Path,
    bifrost_exe: &Path,
    app_dir_override: Option<&Path>,
    skip_codesign: bool,
) -> Result<CuaHelperStatus> {
    if !bifrost_exe.is_file() {
        return Err(AutomationError::NotFound(format!(
            "bifrost executable not found at '{}'",
            bifrost_exe.display()
        )));
    }

    let base_dir = match app_dir_override {
        Some(dir) => dir.to_path_buf(),
        None => data_dir.join("helpers"),
    };
    let app_path = base_dir.join(CUA_HELPER_APP_NAME);
    let macos_dir = app_path.join("Contents").join("MacOS");
    let resources_dir = app_path.join("Contents").join("Resources");
    std::fs::create_dir_all(&macos_dir)?;
    std::fs::create_dir_all(&resources_dir)?;
    std::fs::write(
        resources_dir.join("bifrost.icns"),
        include_bytes!("../../../../assets/bifrost.icns"),
    )?;

    let exe_dst = macos_dir.join(CUA_HELPER_EXECUTABLE_NAME);
    std::fs::copy(helper_install_source(bifrost_exe), &exe_dst)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&exe_dst, std::fs::Permissions::from_mode(0o755))?;
    }

    let plist_path = app_path.join("Contents").join("Info.plist");
    std::fs::write(
        &plist_path,
        render_helper_info_plist(env!("CARGO_PKG_VERSION")),
    )?;

    #[cfg(target_os = "macos")]
    {
        let dry_run = std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1");
        if !skip_codesign && !dry_run {
            codesign_helper_bundle(&app_path)?;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = skip_codesign;
    }

    Ok(probe_cua_helper_status_with_path(data_dir, Some(app_path)))
}

/// Ensures a protocol-compatible `Bifrost Computer Use.app` exists at
/// `data_dir/helpers/Bifrost Computer Use.app` and optionally launches it.
///
/// - When `!force` and an existing managed bundle (or already-running helper) satisfies
///   `CUA_HELPER_PROTOCOL_VERSION`, reuses it in place without deleting, copying, or re-signing
///   so macOS TCC permissions bound to its ad-hoc CDHash remain intact.
/// - Only replaces/signs the managed bundle when missing, corrupted, protocol-incompatible
///   (`< CUA_HELPER_PROTOCOL_VERSION`), or when `force == true`.
pub fn ensure_cua_helper_app(
    data_dir: &Path,
    bifrost_exe: &Path,
    launch: bool,
    force: bool,
) -> Result<CuaHelperStatus> {
    let managed = managed_cua_helper_app_path(data_dir);
    let managed_compatible = is_helper_bundle_compatible(&managed, CUA_HELPER_PROTOCOL_VERSION);

    if !force {
        let probe_path = managed_compatible
            .then(|| managed.clone())
            .or_else(|| read_helper_bundle_protocol_version(&managed).map(|_| managed.clone()));
        let status = probe_cua_helper_status_with_path(data_dir, probe_path);
        let running_compatible = status.running
            && status
                .protocol_version
                .unwrap_or(CUA_HELPER_LEGACY_PROTOCOL_VERSION)
                >= CUA_HELPER_PROTOCOL_VERSION;
        if running_compatible {
            if !launch {
                return Ok(status);
            }
            if managed_compatible {
                return launch_cua_helper_app_at(data_dir, managed);
            }
            return Ok(status);
        }
        if managed_compatible {
            return if launch {
                launch_cua_helper_app_at(data_dir, managed)
            } else {
                Ok(probe_cua_helper_status_with_path(data_dir, Some(managed)))
            };
        }
    }

    super::helper_install::replace(data_dir, bifrost_exe, launch)
}

/// Ensures a protocol-compatible managed helper is installed under `data_dir/helpers/`,
/// reusing an existing compatible bundle without re-signing.
pub fn install_cua_helper_app(data_dir: &Path, bifrost_exe: &Path) -> Result<CuaHelperStatus> {
    ensure_cua_helper_app(data_dir, bifrost_exe, false, false)
}

/// Explicitly forces staging, signing, and launching a fresh managed copy, rolling back on failure.
pub fn reinstall_and_launch_cua_helper(
    data_dir: &Path,
    bifrost_exe: &Path,
) -> Result<CuaHelperStatus> {
    super::helper_install::replace(data_dir, bifrost_exe, true)
}

#[cfg(any(test, target_os = "macos"))]
fn wait_for_helper(data_dir: &Path, timeout: Duration) -> Result<CuaHelperStatus> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let status = probe_cua_helper_status(data_dir);
        if status.running {
            return Ok(status);
        }
        if std::time::Instant::now() >= deadline {
            return Err(AutomationError::ComputerUse(
                "Bifrost Computer Use.app did not start. Check macOS Privacy & Security and retry."
                    .into(),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Returns true when an already-running helper should be restarted on `--launch-helper`:
/// - Accessibility or Screen Recording is still denied (smoothly restarts the unmodified
///   binary to refresh macOS per-PID TCC caches without altering its CDHash), OR
/// - The running helper's `protocol_version` is strictly below `required_protocol_version`.
///
/// Semver differences (e.g. helper `0.0.230` under CLI `0.0.231`) do NOT trigger a restart or
/// reinstall as long as `protocol_version >= required_protocol_version`.
pub(crate) fn should_restart_running_helper(ping: &Value, required_protocol_version: u32) -> bool {
    should_restart_running_helper_for_version(ping, required_protocol_version, None)
}

pub(crate) fn should_restart_running_helper_for_version(
    ping: &Value,
    required_protocol_version: u32,
    _target_version: Option<&str>,
) -> bool {
    let ax_ok = ping
        .get("accessibility_trusted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sr_ok = ping
        .get("screen_recording_granted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !ax_ok || !sr_ok {
        return true;
    }
    helper_ping_protocol_version(ping) < required_protocol_version
}

/// Refreshes or restarts `Bifrost Computer Use.app` after a `bifrost upgrade` completes,
/// gated strictly on `CUA_HELPER_PROTOCOL_VERSION` rather than `CARGO_PKG_VERSION`.
/// - When the installed/running helper already satisfies `CUA_HELPER_PROTOCOL_VERSION`,
///   reuses it in place without copying, re-signing, or restarting (preserving macOS TCC).
/// - When the installed or running helper has `protocol_version < CUA_HELPER_PROTOCOL_VERSION`,
///   refreshes/restarts a compatible helper bundle.
/// - When no helper is installed or running, returns `Ok(None)`.
fn stop_previous_unless_dry_run(data_dir: &Path) {
    if !cfg!(test) && std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() != Ok("1") {
        let _ = super::helper_install::stop_previous(data_dir);
    }
}

pub fn refresh_cua_helper_after_upgrade(
    data_dir: &Path,
    bifrost_exe: &Path,
) -> Result<Option<CuaHelperUpgradeAction>> {
    refresh_cua_helper_after_upgrade_for_protocol(
        data_dir,
        bifrost_exe,
        CUA_HELPER_PROTOCOL_VERSION,
    )
}

pub(crate) fn refresh_cua_helper_after_upgrade_for_protocol(
    data_dir: &Path,
    bifrost_exe: &Path,
    required_protocol_version: u32,
) -> Result<Option<CuaHelperUpgradeAction>> {
    refresh_cua_helper_after_upgrade_with_candidates(
        data_dir,
        bifrost_exe,
        required_protocol_version,
        &cua_helper_search_paths(data_dir),
    )
}

pub(crate) fn refresh_cua_helper_after_upgrade_with_candidates(
    data_dir: &Path,
    bifrost_exe: &Path,
    required_protocol_version: u32,
    candidates: &[PathBuf],
) -> Result<Option<CuaHelperUpgradeAction>> {
    refresh_cua_helper_after_upgrade_with_version(
        data_dir,
        bifrost_exe,
        required_protocol_version,
        env!("CARGO_PKG_VERSION"),
        candidates,
    )
}

pub(crate) fn refresh_cua_helper_after_upgrade_with_version(
    data_dir: &Path,
    bifrost_exe: &Path,
    required_protocol_version: u32,
    _target_version: &str,
    _candidates: &[PathBuf],
) -> Result<Option<CuaHelperUpgradeAction>> {
    let managed = managed_cua_helper_app_path(data_dir);
    let managed_protocol = read_helper_bundle_protocol_version(&managed);
    let status = probe_cua_helper_status(data_dir);
    let running_compatible = !status.running
        || status
            .protocol_version
            .unwrap_or(CUA_HELPER_LEGACY_PROTOCOL_VERSION)
            >= required_protocol_version;

    if let Some(installed_protocol) = managed_protocol {
        let managed_compatible = installed_protocol >= required_protocol_version;
        if managed_compatible {
            if running_compatible {
                return Ok(Some(CuaHelperUpgradeAction::Reused(status)));
            }
            // Managed bundle already satisfies the required protocol; restart the unmodified
            // bundle without copying or re-signing so its CDHash stays intact.
            stop_previous_unless_dry_run(data_dir);
            return Ok(Some(CuaHelperUpgradeAction::Refreshed(
                launch_cua_helper_app_at(data_dir, managed)?,
            )));
        }

        // Managed copy lags behind required protocol: release and replace into
        // `data_dir/helpers/Bifrost Computer Use.app` (never switching runtime dir to /Applications).
        let updated = super::helper_install::replace(data_dir, bifrost_exe, status.running)?;
        return Ok(Some(CuaHelperUpgradeAction::Refreshed(updated)));
    }

    if status.running {
        if running_compatible {
            return Ok(Some(CuaHelperUpgradeAction::Reused(status)));
        }
        return Ok(Some(CuaHelperUpgradeAction::Refreshed(
            reinstall_and_launch_cua_helper(data_dir, bifrost_exe)?,
        )));
    }

    Ok(None)
}

/// Launches the canonical managed helper under `data_dir/helpers/Bifrost Computer Use.app`.
/// - If the managed bundle is already protocol-compatible, launches/reuses it without modifying
///   or re-signing the bundle.
/// - If a running helper is already protocol-compatible and permissions are granted, reuses it
///   in place without killing or overwriting.
/// - If the managed bundle is missing, broken, or protocol-incompatible, automatically releases
///   a fresh copy from the current Bifrost executable/app bundle into `data_dir/helpers/` and
///   launches it.
pub fn launch_cua_helper_app(data_dir: &Path) -> Result<CuaHelperStatus> {
    let managed = managed_cua_helper_app_path(data_dir);
    if is_helper_bundle_compatible(&managed, CUA_HELPER_PROTOCOL_VERSION) {
        return launch_cua_helper_app_at(data_dir, managed);
    }
    if let Some(client) = CuaHelperClient::connect(data_dir) {
        if let Ok(ping) = client.ping() {
            if !should_restart_running_helper(&ping, CUA_HELPER_PROTOCOL_VERSION) {
                let path = read_helper_bundle_protocol_version(&managed).map(|_| managed);
                return Ok(probe_cua_helper_status_with_path(data_dir, path));
            }
        }
    }
    let exe = std::env::current_exe()?;
    ensure_cua_helper_app(data_dir, &exe, true, false)
}

pub(super) fn launch_cua_helper_app_at(
    data_dir: &Path,
    app_path: PathBuf,
) -> Result<CuaHelperStatus> {
    if let Some(client) = CuaHelperClient::connect(data_dir) {
        if let Ok(ping) = client.ping() {
            if !should_restart_running_helper(&ping, CUA_HELPER_PROTOCOL_VERSION) {
                return Ok(probe_cua_helper_status_with_path(data_dir, Some(app_path)));
            }
            if cfg!(test) || std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1")
            {
                return Ok(probe_cua_helper_status_with_path(data_dir, Some(app_path)));
            }
            // Smoothly restart the unmodified binary when macOS per-PID TCC caches still
            // report denied permissions, or when switching off a protocol-incompatible helper.
            let _ = super::helper_install::stop_previous(data_dir);
        }
    }

    if cfg!(test) || std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1") {
        return Ok(probe_cua_helper_status_with_path(data_dir, Some(app_path)));
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};

        let status = Command::new("open")
            .arg("-n")
            .arg("-g")
            .arg("-a")
            .arg(&app_path)
            .arg("--args")
            .arg("__cua-helper")
            .arg("--data-dir")
            .arg(data_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !status.success() {
            return Err(AutomationError::ComputerUse(format!(
                "failed to launch '{}': exit {status}",
                app_path.display()
            )));
        }

        wait_for_helper(data_dir, Duration::from_secs(5))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(AutomationError::Unsupported(format!(
            "launching '{CUA_HELPER_APP_NAME}' is only supported on macOS"
        )))
    }
}

#[derive(Debug, Clone)]
pub struct CuaHelperClient {
    endpoint: CuaHelperEndpoint,
}

impl CuaHelperClient {
    pub fn from_endpoint(endpoint: CuaHelperEndpoint) -> Self {
        Self { endpoint }
    }

    pub fn endpoint(&self) -> &CuaHelperEndpoint {
        &self.endpoint
    }

    pub fn connect(data_dir: &Path) -> Option<Self> {
        let endpoint = read_cua_helper_endpoint(data_dir)?;
        if endpoint.port == 0 || endpoint.token.is_empty() {
            return None;
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], endpoint.port));
        let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).ok()?;
        drop(stream);
        Some(Self { endpoint })
    }

    pub fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        read_timeout: Duration,
    ) -> Result<Value> {
        self.call_inner(method, params, read_timeout, None)
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn call_inner_with_approval(
        &self,
        method: &str,
        params: Value,
        read_timeout: Duration,
        approve: Option<&super::approval_channel::Check<'_>>,
    ) -> Result<Value> {
        self.call_inner(method, params, read_timeout, approve)
    }

    fn call_inner(
        &self,
        method: &str,
        params: Value,
        read_timeout: Duration,
        approve: Option<&super::approval_channel::Check<'_>>,
    ) -> Result<Value> {
        let addr = SocketAddr::from(([127, 0, 0, 1], self.endpoint.port));
        let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|err| {
            AutomationError::ComputerUse(format!(
                "failed to connect to CUA helper on 127.0.0.1:{}: {err}",
                self.endpoint.port
            ))
        })?;
        let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
        let _ = stream.set_read_timeout(Some(read_timeout));

        let req = HelperRpcRequest {
            token: self.endpoint.token.clone(),
            method: method.to_string(),
            params,
        };
        let mut wire = serde_json::to_string(&req)?;
        wire.push('\n');
        stream.write_all(wire.as_bytes())?;
        stream.flush()?;

        let resp = super::approval_channel::read_reply(stream, approve)?;
        if resp.ok {
            Ok(resp.result.unwrap_or(Value::Null))
        } else {
            Err(decode_helper_error(
                resp.error.as_deref().unwrap_or("unknown CUA helper error"),
            ))
        }
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let deadline = rpc_deadline(method, &params);
        self.call_with_timeout(method, params, deadline)
    }

    pub fn call_overlay(&self, method: &str, params: Value) -> Result<Value> {
        self.call_with_timeout(method, params, OVERLAY_READ_TIMEOUT)
    }

    pub fn ping(&self) -> Result<Value> {
        self.call_overlay("ping", json!({}))
    }

    pub fn overlay_show(&self) -> Result<Value> {
        self.call_overlay("overlay.show", json!({}))
    }

    pub fn overlay_hide(&self) -> Result<Value> {
        self.call_overlay("overlay.hide", json!({}))
    }

    pub fn cursor_move(&self, x: f64, y: f64) -> Result<Value> {
        self.call_overlay("overlay.cursor_move", json!({ "x": x, "y": y }))
    }

    pub fn cursor_click(&self, x: f64, y: f64, button: &str) -> Result<Value> {
        self.call_overlay(
            "overlay.cursor_click",
            json!({ "x": x, "y": y, "button": button }),
        )
    }

    pub fn cursor_drag(&self, x: f64, y: f64) -> Result<Value> {
        self.call_overlay("overlay.cursor_drag", json!({ "x": x, "y": y }))
    }

    pub fn execute_cua(&self, op: &str, args: &Value) -> Result<Value> {
        self.call("cua.execute", json!({ "op": op, "args": args }))
    }

    pub fn execute_cua_with_config(
        &self,
        op: &str,
        args: &Value,
        config: &AutomationConfig,
    ) -> Result<Value> {
        self.call(
            "cua.execute",
            json!({ "op": op, "args": args, "config": config }),
        )
    }

    pub fn poll_abort(&self) -> Result<bool> {
        let val = self.call_overlay("abort.poll", json!({}))?;
        Ok(val.get("aborted").and_then(Value::as_bool).unwrap_or(false))
    }

    pub fn reset_abort(&self) -> Result<Value> {
        self.call_overlay("abort.reset", json!({}))
    }

    pub fn request_permission_consent(&self, permission_id: &str) -> Result<Value> {
        self.call_with_timeout(
            "permissions.request",
            json!({ "permission_id": permission_id }),
            PERMISSION_READ_TIMEOUT,
        )
    }

    pub fn open_permission_settings(&self, permission_id: &str) -> Result<Value> {
        self.call_with_timeout(
            "permissions.open",
            json!({ "permission_id": permission_id, "fresh_process": true }),
            PERMISSION_READ_TIMEOUT,
        )
    }

    pub fn capture_capabilities(&self) -> Result<Value> {
        self.call_overlay("capture.capabilities", json!({}))
    }

    pub fn capture_screenshot(&self, req: &HelperCaptureRequest) -> Result<ScreenshotOutput> {
        let val = self.call("capture.screenshot", serde_json::to_value(req)?)?;
        serde_json::from_value(val).map_err(AutomationError::from)
    }

    pub fn shutdown(&self) -> Result<Value> {
        self.call_overlay("shutdown", json!({}))
    }
}

pub fn encode_helper_error(err: &AutomationError) -> String {
    match err {
        AutomationError::PermissionDenied(m) => format!("permission_denied:{m}"),
        AutomationError::PolicyDenied(m) => format!("policy_denied:{m}"),
        AutomationError::Aborted(m) => format!("aborted:{m}"),
        AutomationError::InvalidArgument(m) => format!("invalid_argument:{m}"),
        AutomationError::NotFound(m) => format!("not_found:{m}"),
        AutomationError::Unsupported(m) => format!("unsupported:{m}"),
        AutomationError::BrowserCdp(m) => format!("browser_cdp:{m}"),
        AutomationError::Io(e) => format!("io:{e}"),
        AutomationError::Json(e) => format!("json:{e}"),
        AutomationError::Structured(s) => format!("structured:{}", s.to_compact_json()),
        AutomationError::ComputerUse(m) => m.clone(),
    }
}

pub fn decode_helper_error(raw: &str) -> AutomationError {
    if let Some(json_str) = raw.strip_prefix("structured:") {
        if let Some(parsed) = crate::error::StructuredAutomationError::from_json_str(json_str) {
            return AutomationError::from_structured(parsed);
        }
    }
    if let Some(m) = raw.strip_prefix("permission_denied:") {
        AutomationError::PermissionDenied(m.to_string())
    } else if let Some(m) = raw.strip_prefix("policy_denied:") {
        AutomationError::PolicyDenied(m.to_string())
    } else if let Some(m) = raw.strip_prefix("aborted:") {
        AutomationError::Aborted(m.to_string())
    } else if let Some(m) = raw.strip_prefix("invalid_argument:") {
        AutomationError::InvalidArgument(m.to_string())
    } else if let Some(m) = raw.strip_prefix("not_found:") {
        AutomationError::NotFound(m.to_string())
    } else if let Some(m) = raw.strip_prefix("unsupported:") {
        AutomationError::Unsupported(m.to_string())
    } else if let Some(m) = raw.strip_prefix("browser_cdp:") {
        AutomationError::BrowserCdp(m.to_string())
    } else if let Some(m) = raw.strip_prefix("io:") {
        AutomationError::Io(std::io::Error::other(m))
    } else if let Some(m) = raw.strip_prefix("json:") {
        AutomationError::InvalidArgument(format!("json error: {m}"))
    } else {
        AutomationError::ComputerUse(raw.to_string())
    }
}

// Endpoint fields are a startup snapshot. Revoked or missing grants must
// never be restored from it when interpreting a live permission check.
fn live_required_permissions(ping: &Value) -> (bool, bool) {
    let granted = |key: &str| ping.get(key).and_then(Value::as_bool) == Some(true);
    (
        granted("accessibility_trusted"),
        granted("screen_recording_granted"),
    )
}

pub fn probe_cua_helper_status_with_path(
    data_dir: &Path,
    installed_path: Option<PathBuf>,
) -> CuaHelperStatus {
    let installed_protocol_version = installed_path
        .as_deref()
        .and_then(read_helper_bundle_protocol_version);
    let installed_bundle_version = installed_path
        .as_deref()
        .and_then(read_helper_bundle_short_version);
    let installed = installed_protocol_version.is_some();
    let signed = installed_path
        .as_deref()
        .is_some_and(is_helper_bundle_signed);
    let app_path = installed_path
        .unwrap_or_else(|| data_dir.join("helpers").join(CUA_HELPER_APP_NAME))
        .display()
        .to_string();

    if let Some(client) = CuaHelperClient::connect(data_dir) {
        if let Ok(ping) = client.ping() {
            let pid = ping
                .get("pid")
                .and_then(Value::as_u64)
                .map(|v| v as u32)
                .or(Some(client.endpoint.pid));
            let running_protocol_version = helper_ping_protocol_version(&ping);
            let running_version = ping
                .get("version")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .or(installed_bundle_version);
            let (ax, sr) = live_required_permissions(&ping);
            let automation_permission = ping
                .get("automation_permission")
                .cloned()
                .and_then(|v| serde_json::from_value::<PermissionState>(v).ok())
                .unwrap_or(client.endpoint.automation_permission);
            let screencapturekit_available = ping
                .get("screencapturekit_available")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let frontmost_app = ping
                .get("frontmost_app")
                .cloned()
                .and_then(|v| serde_json::from_value::<crate::computer::AppSummary>(v).ok());
            let upgrade_required = running_protocol_version < CUA_HELPER_PROTOCOL_VERSION;
            return CuaHelperStatus {
                installed,
                app_path,
                bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
                signed,
                running: true,
                pid,
                bundle_version: running_version,
                protocol_version: Some(running_protocol_version),
                required_protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                upgrade_required,
                accessibility_trusted: ax,
                screen_recording_granted: sr,
                automation_permission,
                overlay_available: true,
                screencapturekit_available,
                frontmost_app,
            };
        }
    }

    let upgrade_required =
        installed_protocol_version.is_some_and(|version| version < CUA_HELPER_PROTOCOL_VERSION);
    CuaHelperStatus {
        installed,
        app_path,
        bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
        signed,
        running: false,
        pid: None,
        bundle_version: installed_bundle_version,
        protocol_version: installed_protocol_version,
        required_protocol_version: CUA_HELPER_PROTOCOL_VERSION,
        upgrade_required,
        accessibility_trusted: false,
        screen_recording_granted: false,
        automation_permission: PermissionState::Unknown,
        overlay_available: false,
        screencapturekit_available: false,
        frontmost_app: None,
    }
}

pub fn probe_cua_helper_status(data_dir: &Path) -> CuaHelperStatus {
    let installed = find_installed_cua_helper_app(data_dir);
    probe_cua_helper_status_with_path(data_dir, installed)
}

/// Best-effort forwards a macOS TCC permission registration/consent request
/// (`permissions.request`) to a running `Bifrost Computer Use.app` helper without opening a
/// duplicate System Settings window. Returns `true` if a live helper handled the request.
pub fn try_request_cua_helper_permission_consent(data_dir: &Path, permission_id: &str) -> bool {
    if require_permission_settings_url(permission_id).is_err() {
        return false;
    }
    let Some(client) = CuaHelperClient::connect(data_dir) else {
        return false;
    };
    client.request_permission_consent(permission_id).is_ok()
}

/// Forwards a macOS TCC permission consent/settings request to the running
/// `Bifrost Computer Use.app` helper so the consent dialog and System Settings entry
/// bind to `com.bifrost.computer-use`.
pub fn open_cua_helper_permission_settings(data_dir: &Path, permission_id: &str) -> Result<String> {
    open_permission_with_launch(data_dir, permission_id, launch_cua_helper_app)
}

fn open_permission_with_launch(
    data_dir: &Path,
    permission_id: &str,
    launch: impl FnOnce(&Path) -> Result<CuaHelperStatus>,
) -> Result<String> {
    let url = require_permission_settings_url(permission_id)?;
    let client = CuaHelperClient::connect(data_dir).ok_or_else(|| {
        AutomationError::NotFound(format!(
            "{CUA_HELPER_APP_NAME} helper is not running. Run `bifrost remote setup --launch-helper --open`."
        ))
    })?;
    let resp = client.open_permission_settings(permission_id)?;
    if resp.get("restart_for_consent") == Some(&Value::Bool(true)) {
        // The fresh process must only request consent. Calling permissions.open
        // again would delete the newly registered entry.
        super::helper_install::stop_previous(data_dir)?;
        launch(data_dir)?;
        CuaHelperClient::connect(data_dir)
            .ok_or_else(|| {
                AutomationError::ComputerUse(
                    "Helper exited before permission registration. Launch it and retry.".into(),
                )
            })?
            .request_permission_consent(permission_id)?;
    }
    Ok(resp
        .get("opened_url")
        .and_then(Value::as_str)
        .unwrap_or(url)
        .to_string())
}

/// The host handles policy, abort, approval, status and batch orchestration.
/// Native operations always run under the helper's identity, irrespective
/// of any existing grants the terminal or desktop may have.
#[cfg(any(target_os = "macos", test))]
pub(super) fn execute_on_helper(
    data_dir: &Path,
    op: &str,
    args: &Value,
    config: &AutomationConfig,
    host: &super::ComputerService,
) -> Result<Value> {
    super::helper_recovery::execute_on_helper_with_recovery(
        data_dir,
        op,
        args,
        config,
        host,
        super::helper_recovery::recover_cua_helper_without_resign,
    )
}

/// Attempts fast native ScreenCaptureKit capture through the live `Bifrost Computer Use.app`
/// helper (`capture.screenshot` RPC).
///
/// - Returns `Some(Ok(shot))` when the helper captured the screenshot.
/// - Returns `Some(Err(err))` immediately (fail-closed) for policy, abort, argument, or
///   not-found errors so blocked-app/abort guardrails can never be bypassed by fallback.
/// - Returns `None` when the helper is unavailable, lacks Screen Recording permission, or
///   returned a transient/unsupported error so the caller can gracefully fall back locally.
pub fn try_capture_screenshot_via_helper_inner(
    data_dir: &Path,
    req: &HelperCaptureRequest,
) -> Option<Result<ScreenshotOutput>> {
    let endpoint = read_cua_helper_endpoint(data_dir)?;
    if endpoint.port == 0 || endpoint.token.is_empty() {
        return None;
    }
    let client = CuaHelperClient::from_endpoint(endpoint);
    if !client.endpoint.screen_recording_granted {
        // Endpoint snapshot predates a live TCC grant; probe once via ping.
        let ping = client.ping().ok()?;
        let live_sr = ping
            .get("screen_recording_granted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !live_sr {
            return None;
        }
    }
    match client.capture_screenshot(req) {
        Ok(shot) => Some(Ok(shot)),
        Err(err) => {
            if !is_helper_capture_fallback_allowed(&err) {
                Some(Err(err))
            } else {
                None
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn try_capture_screenshot_via_helper(
    data_dir: &Path,
    req: &HelperCaptureRequest,
) -> Option<Result<ScreenshotOutput>> {
    if cfg!(test) {
        return None;
    }
    try_capture_screenshot_via_helper_inner(data_dir, req)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tempfile::tempdir;

    fn spawn_mock_helper_server(
        token: String,
        restart: bool,
    ) -> (u16, Arc<AtomicBool>, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock helper");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        let handle = std::thread::spawn(move || {
            let mut consent = Vec::new();
            let mut aborted = false;
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut line = String::new();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            continue;
                        }
                        let resp = match serde_json::from_str::<HelperRpcRequest>(line.trim()) {
                            Ok(req) if req.token != token => HelperRpcResponse::err("unauthorized"),
                            Ok(req) => match req.method.as_str() {
                                "ping" => HelperRpcResponse::ok(json!({
                                    "bundle_id": CUA_HELPER_BUNDLE_ID,
                                    "protocol_version": CUA_HELPER_PROTOCOL_VERSION,
                                    "pid": 4242,
                                    "accessibility_trusted": true,
                                    "screen_recording_granted": true,
                                    "automation_permission": "granted",
                                    "overlay_visible": true,
                                    "aborted": aborted,
                                    "screencapturekit_available": true,
                                    "capture_rpc_supported": true,
                                })),
                                "capture.capabilities" => HelperRpcResponse::ok(json!({
                                    "available": true,
                                    "screenshot_manager_available": true,
                                    "stream_available": true,
                                    "screen_recording_granted": true,
                                    "screen_locked": false,
                                })),
                                "capture.screenshot" => {
                                    if aborted {
                                        HelperRpcResponse::err(encode_helper_error(
                                            &AutomationError::Aborted("esc".into()),
                                        ))
                                    } else if let Ok(cap_req) =
                                        serde_json::from_value::<HelperCaptureRequest>(req.params)
                                    {
                                        if cap_req.window_id.is_some_and(|w| {
                                            cap_req.blocked_window_ids.contains(&w)
                                        }) || cap_req.app.as_deref() == Some("1Password")
                                        {
                                            HelperRpcResponse::err(encode_helper_error(
                                                &AutomationError::PolicyDenied(
                                                    "blocked sensitive application".into(),
                                                ),
                                            ))
                                        } else if cap_req.app.as_deref() == Some("MissingApp")
                                            && cap_req.strict_app_window
                                        {
                                            HelperRpcResponse::err(encode_helper_error(
                                                &AutomationError::NotFound(
                                                    "no on-screen window".into(),
                                                ),
                                            ))
                                        } else if cap_req.app.as_deref() == Some("ForceFallback") {
                                            HelperRpcResponse::err(encode_helper_error(
                                                &AutomationError::Unsupported(
                                                    "sck unavailable".into(),
                                                ),
                                            ))
                                        } else {
                                            let method = if cap_req.display_index == Some(2) {
                                                "helper_sck_stream"
                                            } else {
                                                "helper_sck"
                                            };
                                            let shot = ScreenshotOutput {
                                                mime_type: cap_req.format.mime_type().to_string(),
                                                data_base64: "AAAA".to_string(),
                                                width: Some(1920),
                                                height: Some(1080),
                                                logical_width: Some(960.0),
                                                logical_height: Some(540.0),
                                                scale_x: Some(2.0),
                                                scale_y: Some(2.0),
                                                device_pixel_ratio: Some(2.0),
                                                origin_x: Some(0.0),
                                                origin_y: Some(0.0),
                                                window_id: cap_req.window_id,
                                                display_index: cap_req.display_index,
                                                app: cap_req.app.clone(),
                                                coordinate_space: Some("image".to_string()),
                                                capture_method: Some(method.to_string()),
                                                redacted_window_count: (!cap_req
                                                    .blocked_window_ids
                                                    .is_empty())
                                                .then_some(cap_req.blocked_window_ids.len()),
                                                ..Default::default()
                                            };
                                            HelperRpcResponse::ok(
                                                serde_json::to_value(shot).unwrap(),
                                            )
                                        }
                                    } else {
                                        HelperRpcResponse::err("invalid_argument: bad capture req")
                                    }
                                }
                                "permissions.request" => {
                                    consent.push(format!(
                                        "request:{}",
                                        req.params["permission_id"].as_str().unwrap_or_default()
                                    ));
                                    let perm_id = req
                                        .params
                                        .get("permission_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    match require_permission_settings_url(perm_id) {
                                        Ok(_) => HelperRpcResponse::ok(json!({
                                            "permission_id": perm_id,
                                            "accessibility_trusted": true,
                                            "screen_recording_granted": true,
                                            "automation_permission": "granted",
                                        })),
                                        Err(err) => {
                                            HelperRpcResponse::err(encode_helper_error(&err))
                                        }
                                    }
                                }
                                "permissions.open" if restart => {
                                    consent.push("reset".to_string());
                                    assert_eq!(req.params["fresh_process"], true);
                                    HelperRpcResponse::ok(json!({"restart_for_consent":true}))
                                }
                                "permissions.open" => {
                                    let perm_id = req
                                        .params
                                        .get("permission_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    match require_permission_settings_url(perm_id) {
                                        Ok(url) => HelperRpcResponse::ok(json!({
                                            "permission_id": perm_id,
                                            "opened_url": url,
                                            "automation_permission": "granted",
                                        })),
                                        Err(err) => {
                                            HelperRpcResponse::err(encode_helper_error(&err))
                                        }
                                    }
                                }
                                "overlay.show"
                                | "overlay.hide"
                                | "overlay.cursor_move"
                                | "overlay.cursor_click"
                                | "overlay.cursor_drag" => HelperRpcResponse::ok(json!({
                                    "method": req.method,
                                    "params": req.params,
                                })),
                                "cua.execute" => {
                                    let op =
                                        req.params.get("op").and_then(Value::as_str).unwrap_or("");
                                    if op == "abort" {
                                        aborted = true;
                                        HelperRpcResponse::ok(json!({"aborted": true}))
                                    } else if op == "fail_perm" {
                                        HelperRpcResponse::err(encode_helper_error(
                                            &AutomationError::PermissionDenied("no ax".into()),
                                        ))
                                    } else {
                                        HelperRpcResponse::ok(json!({
                                            "delegated": true,
                                            "op": op,
                                        }))
                                    }
                                }
                                "inputs.release" => {
                                    HelperRpcResponse::ok(json!({"released": !restart}))
                                }
                                "abort.poll" => {
                                    HelperRpcResponse::ok(json!({ "aborted": aborted, "status":{
                                        "aborted":aborted, "reason":"Escape", "escape_listener_active":true
                                    }}))
                                }
                                "abort.reset" => {
                                    aborted = restart;
                                    HelperRpcResponse::ok(json!({ "aborted": aborted }))
                                }
                                "shutdown" => {
                                    stop_bg.store(true, Ordering::SeqCst);
                                    HelperRpcResponse::ok(json!({ "stopping": true }))
                                }
                                other => {
                                    HelperRpcResponse::err(format!("unknown method '{other}'"))
                                }
                            },
                            Err(e) => HelperRpcResponse::err(format!("bad json: {e}")),
                        };
                        let mut out = serde_json::to_string(&resp).unwrap();
                        out.push('\n');
                        let _ = stream.write_all(out.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            consent
        });
        (port, stop, handle)
    }

    #[test]
    fn managed_install_uses_only_a_matching_sibling_helper() {
        let dir = tempdir().unwrap();
        let contents = dir.path().join("Bifrost.app/Contents");
        let sidecar = contents.join("Resources/resources/bin/bifrost");
        std::fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
        std::fs::write(&sidecar, b"full cli").unwrap();
        assert_eq!(helper_install_source(&sidecar), sidecar);

        let app = contents.join("Helpers").join(CUA_HELPER_APP_NAME);
        let binary = app.join("Contents/MacOS").join(CUA_HELPER_EXECUTABLE_NAME);
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"lightweight").unwrap();
        let plist = app.join("Contents/Info.plist");
        std::fs::write(&plist, "<plist/>").unwrap();
        assert_eq!(helper_install_source(&sidecar), sidecar);
        std::fs::write(&plist, render_helper_info_plist("1.0")).unwrap();
        let other = contents.join("MacOS/bifrost");
        assert_eq!(helper_install_source(&other), other);

        let status = install_cua_helper_app_in(dir.path(), &sidecar, None, true).unwrap();
        let installed = Path::new(&status.app_path)
            .join("Contents/MacOS")
            .join(CUA_HELPER_EXECUTABLE_NAME);
        assert_eq!(std::fs::read(installed).unwrap(), b"lightweight");
        assert_eq!(std::fs::read(sidecar).unwrap(), b"full cli");
    }

    #[test]
    fn install_helper_bundle_writes_valid_plist_and_executable() {
        let dir = tempdir().unwrap();
        let fake_exe = dir.path().join("bifrost");
        std::fs::write(&fake_exe, b"#!/bin/sh\necho ok\n").unwrap();

        let status =
            install_cua_helper_app_in(dir.path(), &fake_exe, None, true).expect("install helper");
        assert!(status.installed);
        assert_eq!(status.bundle_id, CUA_HELPER_BUNDLE_ID);
        assert!(!status.running);
        assert!(!status.signed);
        assert_eq!(status.pid, None);

        let app_dir = PathBuf::from(&status.app_path);
        assert!(is_valid_helper_bundle(&app_dir));
        let exe_path = app_dir
            .join("Contents/MacOS")
            .join(CUA_HELPER_EXECUTABLE_NAME);
        assert!(exe_path.is_file());

        let plist = std::fs::read_to_string(app_dir.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains(CUA_HELPER_BUNDLE_ID));
        assert!(plist.contains("<key>CFBundleIconFile</key>\n  <string>bifrost.icns</string>"));
        assert_eq!(
            std::fs::read(app_dir.join("Contents/Resources/bifrost.icns")).unwrap(),
            include_bytes!("../../../../assets/bifrost.icns").as_slice()
        );
        assert!(plist.contains(CUA_HELPER_EXECUTABLE_NAME));
        assert!(plist.contains("<key>LSUIElement</key>"));
        assert!(plist.contains("<true/>"));
        assert!(plist.contains("NSAccessibilityUsageDescription"));
        assert!(plist.contains("NSScreenCaptureUsageDescription"));
        assert!(plist.contains("NSAppleEventsUsageDescription"));

        // Simulate signed bundle marker and verify status reflects signed = true.
        let sig_dir = app_dir.join("Contents/_CodeSignature");
        std::fs::create_dir_all(&sig_dir).unwrap();
        std::fs::write(sig_dir.join("CodeResources"), b"<plist/>").unwrap();
        let probed = probe_cua_helper_status_with_path(dir.path(), Some(app_dir.clone()));
        assert!(probed.installed);
        assert!(probed.signed);

        // Missing executable fails with NotFound.
        let missing = install_cua_helper_app_in(
            dir.path(),
            &dir.path().join("does-not-exist"),
            Some(&dir.path().join("custom")),
            true,
        );
        assert!(matches!(missing, Err(AutomationError::NotFound(_))));

        // Custom override directory works.
        let custom_root = dir.path().join("custom-apps");
        let custom = install_cua_helper_app_in(dir.path(), &fake_exe, Some(&custom_root), true)
            .expect("custom install");
        assert!(custom.installed);
        assert!(custom.app_path.contains("custom-apps"));

        // Discovery finds the installed bundle from candidates.
        let found = find_installed_cua_helper_app_in(&[
            dir.path().join("nonexistent.app"),
            app_dir.clone(),
        ]);
        assert_eq!(found, Some(app_dir));

        // Dry-run / test launch is a safe no-op.
        let launched = launch_cua_helper_app(dir.path()).expect("dry run launch");
        assert!(launched.installed);

        // Bundle path extraction from a Bifrost.app executable.
        let extracted = bundled_helper_from_exe(Path::new(
            "/Applications/Bifrost.app/Contents/MacOS/bifrost-desktop",
        ));
        assert_eq!(
            extracted,
            Some(PathBuf::from(
                "/Applications/Bifrost.app/Contents/Helpers/Bifrost Computer Use.app"
            ))
        );
        assert_eq!(
            bundled_helper_from_exe(Path::new("/usr/local/bin/bifrost")),
            None
        );

        // Empty version falls back to 0.0.0.
        assert!(render_helper_info_plist("  ").contains("<string>0.0.0</string>"));
    }

    #[test]
    fn missing_or_malformed_ping_grants_are_not_trusted() {
        assert_eq!(live_required_permissions(&json!({})), (false, false));
        assert_eq!(
            live_required_permissions(&json!({
                "accessibility_trusted": "true", "screen_recording_granted": true,
            })),
            (false, true)
        );
        assert_eq!(
            live_required_permissions(&json!({
                "accessibility_trusted": true, "screen_recording_granted": false,
            })),
            (true, false)
        );
    }

    #[test]
    fn consent_after_reset_uses_the_new_endpoint_and_never_resets_twice() {
        for available in [true, false] {
            let dir = tempdir().unwrap();
            let token = "old".to_string();
            let (port, _, handle) = spawn_mock_helper_server(token.clone(), true);
            let endpoint = CuaHelperEndpoint {
                port,
                token,
                pid: 4242,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: false,
                screen_recording_granted: true,
                automation_permission: PermissionState::Unknown,
            };
            let path = write_cua_helper_endpoint(dir.path(), &endpoint).unwrap();
            let cleanup = std::thread::spawn(move || {
                assert_eq!(handle.join().unwrap(), ["reset"]);
                std::fs::remove_file(path).unwrap();
            });
            let (next, stop, server) = spawn_mock_helper_server("fresh".into(), true);
            let answer = open_permission_with_launch(dir.path(), "accessibility", |data| {
                assert!(read_cua_helper_endpoint(data).is_none());
                if available {
                    write_cua_helper_endpoint(
                        data,
                        &CuaHelperEndpoint {
                            port: next,
                            token: "fresh".into(),
                            pid: 4243,
                            ..endpoint
                        },
                    )?;
                }
                Ok(probe_cua_helper_status(data))
            });
            cleanup.join().unwrap();
            stop.store(true, Ordering::SeqCst);
            let calls = server.join().unwrap();
            if available {
                assert_eq!(calls, ["request:accessibility"]);
                assert!(answer.unwrap().contains("Privacy_Accessibility"));
            } else {
                assert!(calls.is_empty());
                assert!(answer
                    .unwrap_err()
                    .to_string()
                    .contains("before permission registration"));
            }
        }
    }

    #[test]
    fn replacement_waits_for_authenticated_shutdown_and_endpoint_cleanup() {
        let dir = tempdir().unwrap();
        let token = "replace-helper".to_string();
        let (port, _, handle) = spawn_mock_helper_server(token.clone(), false);
        let path = write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port,
                token,
                pid: 4242,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: false,
                screen_recording_granted: true,
                automation_permission: PermissionState::Unknown,
            },
        )
        .unwrap();
        let cleanup = std::thread::spawn(move || {
            handle.join().unwrap();
            std::fs::remove_file(path).unwrap();
        });
        crate::computer::helper_install::stop_previous(dir.path()).unwrap();
        assert!(read_cua_helper_endpoint(dir.path()).is_none());
        cleanup.join().unwrap();
    }

    #[tokio::test]
    async fn host_polls_native_escape_and_requires_reset_and_release_acknowledgements() {
        for fail in [false, true] {
            let data = tempdir().unwrap();
            let token = "abort-test".to_string();
            let (port, stop, server) = spawn_mock_helper_server(token.clone(), fail);
            write_cua_helper_endpoint(
                data.path(),
                &CuaHelperEndpoint {
                    token,
                    port,
                    pid: 4242,
                    bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                    protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                    accessibility_trusted: true,
                    screen_recording_granted: true,
                    automation_permission: PermissionState::Unknown,
                },
            )
            .unwrap();
            let host = crate::AutomationManager::new(data.path().into(), None);
            let cli = CuaHelperClient::connect(data.path()).unwrap();
            let mut settings = host.config();
            settings.browser_use.enabled = true;
            host.update_config(settings).unwrap();
            cli.execute_cua("abort", &json!({})).unwrap();
            // No UI poll before this browser command. Navigation must stop before CDP connects.
            let scope = crate::policy::AutomationScope::Control;
            assert!(matches!(
                host.execute_browser("navigate", &json!({"url":"about:blank"}), scope)
                    .await,
                Err(AutomationError::Aborted(_))
            ));
            assert!(host.computer.abort_switch.is_aborted());
            let status = host.abort_status();
            assert!(status.aborted && status.escape_listener_active);
            assert_eq!(status.reason.as_deref(), Some("Escape"));
            assert_eq!(host.reset_abort().aborted, fail);
            assert!(host.trigger_abort("local").aborted);
            assert!(cli.poll_abort().unwrap());
            let mut cfg = AutomationConfig::default();
            cfg.computer_use.enabled = true;
            let service = crate::computer::ComputerService::new(
                Arc::new(crate::computer::test_backend::MinimalBackend::new()),
                crate::policy::AbortSwitch::new(),
            )
            .with_data_dir(data.path().into());
            let report = service
                .execute_command(
                    "batch",
                    &json!({"steps":[
                        {"command":"key_down","args":{"app":"Notes","key":"a","settle":false}},
                        {"command":"invalid","args":{"app":"Notes"}}
                    ]}),
                    crate::policy::AutomationScope::Control,
                    &cfg,
                )
                .unwrap();
            assert_eq!(report["ok"], false);
            assert_eq!(report["cleaned_up_inputs"], !fail);
            assert_eq!(report.get("cleanup_error").is_some(), fail);
            assert_eq!(report["completed"], 1, "{report}");
            stop.store(true, Ordering::SeqCst);
            server.join().unwrap();
        }
    }

    #[test]
    fn native_rpc_budget_allows_maximum_hold_settle_and_approval_wait() {
        let params = json!({"op":"click","args":{"click_count":3,"duration_ms":5000,"settle_ms":10000},
            "config":{"computer_use":{"approval_wait_timeout_ms":20000}}});
        assert_eq!(
            rpc_deadline("cua.execute", &params),
            Duration::from_secs(60)
        );
        assert_eq!(
            rpc_deadline(
                "cua.execute",
                &json!({"args":{"wait_for_approval_ms":u64::MAX}})
            ),
            Duration::from_secs(100)
        );
        assert_eq!(rpc_deadline("ping", &params), CUA_READ_TIMEOUT);
    }

    #[test]
    fn client_rpc_roundtrip_token_validation_and_probe_status() {
        let dir = tempdir().unwrap();
        let token = "secret-helper-token".to_string();
        let (port, stop, handle) = spawn_mock_helper_server(token.clone(), false);

        let ep = CuaHelperEndpoint {
            port,
            token: token.clone(),
            pid: 4242,
            bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
            protocol_version: CUA_HELPER_PROTOCOL_VERSION,
            accessibility_trusted: true,
            screen_recording_granted: true,
            automation_permission: PermissionState::Granted,
        };
        let ep_path = write_cua_helper_endpoint(dir.path(), &ep).expect("write endpoint");
        assert!(ep_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&ep_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(read_cua_helper_endpoint(dir.path()), Some(ep.clone()));

        let client = CuaHelperClient::connect(dir.path()).expect("connect to mock helper");
        assert_eq!(client.endpoint().port, port);

        for op in ["state", "screenshot", "click"] {
            let result = execute_on_helper(
                dir.path(),
                op,
                &json!({"include_screenshot": true}),
                &AutomationConfig::default(),
                &crate::computer::ComputerService::with_default_backend(
                    crate::policy::AbortSwitch::new(),
                ),
            )
            .unwrap();
            assert_eq!(result["op"], op);
        }
        let ping = client.ping().expect("ping");
        assert_eq!(ping["pid"], 4242);
        assert_eq!(ping["accessibility_trusted"], true);

        assert_eq!(client.overlay_show().unwrap()["method"], "overlay.show");
        assert_eq!(client.overlay_hide().unwrap()["method"], "overlay.hide");
        let mv = client.cursor_move(120.5, 240.0).unwrap();
        assert_eq!(mv["params"]["x"], 120.5);
        let clk = client.cursor_click(10.0, 20.0, "right").unwrap();
        assert_eq!(clk["params"]["button"], "right");
        let drg = client.cursor_drag(30.0, 40.0).unwrap();
        assert_eq!(drg["params"]["y"], 40.0);

        let exec_res = client
            .execute_cua("click", &json!({"x": 1, "y": 2}))
            .unwrap();
        assert_eq!(exec_res["delegated"], true);
        let exec_cfg = client
            .execute_cua_with_config("click", &json!({}), &AutomationConfig::default())
            .unwrap();
        assert_eq!(exec_cfg["op"], "click");

        let err_res = client.execute_cua("fail_perm", &json!({}));
        assert!(matches!(err_res, Err(AutomationError::PermissionDenied(_))));

        assert!(!client.poll_abort().unwrap());
        assert_eq!(client.reset_abort().unwrap()["aborted"], false);

        // Probe status detects live running helper including automation permission.
        let live_status = wait_for_helper(dir.path(), Duration::ZERO).unwrap();
        assert!(live_status.running);
        assert_eq!(live_status.pid, Some(4242));
        assert!(live_status.accessibility_trusted);
        assert!(live_status.screen_recording_granted);
        assert_eq!(live_status.automation_permission, PermissionState::Granted);
        assert!(live_status.overlay_available);

        // Permission request & open forwarding to live helper succeed and validate permission IDs.
        assert!(try_request_cua_helper_permission_consent(
            dir.path(),
            "screen_recording"
        ));
        assert!(!try_request_cua_helper_permission_consent(
            dir.path(),
            "bogus"
        ));
        assert!(
            open_cua_helper_permission_settings(dir.path(), "screen_recording")
                .unwrap()
                .ends_with("Privacy_ScreenCapture")
        );
        let opened_auto = open_cua_helper_permission_settings(dir.path(), "automation")
            .expect("forward automation permission");
        assert!(opened_auto.contains("Privacy_Automation"));
        assert!(matches!(
            open_cua_helper_permission_settings(dir.path(), "bogus"),
            Err(AutomationError::InvalidArgument(_))
        ));

        // Legacy endpoint JSON without automation_permission deserializes as Unknown.
        let legacy_ep: CuaHelperEndpoint = serde_json::from_value(json!({
            "port": port,
            "token": "legacy",
            "pid": 100,
            "bundle_id": CUA_HELPER_BUNDLE_ID,
            "accessibility_trusted": true,
            "screen_recording_granted": false,
        }))
        .expect("legacy endpoint deser");
        assert_eq!(legacy_ep.automation_permission, PermissionState::Unknown);

        // Invalid token is rejected.
        let bad_client = CuaHelperClient::from_endpoint(CuaHelperEndpoint {
            token: "wrong-token".to_string(),
            ..ep
        });
        assert!(bad_client.ping().is_err());

        // Shutdown stops the mock server cleanly.
        assert_eq!(client.shutdown().unwrap()["stopping"], true);
        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();

        // Unreachable endpoint returns None on connect, false on best-effort consent, NotFound on permission forward, and non-running on probe.
        assert!(CuaHelperClient::connect(dir.path()).is_none());
        assert!(!try_request_cua_helper_permission_consent(
            dir.path(),
            "automation"
        ));
        assert!(matches!(
            open_cua_helper_permission_settings(dir.path(), "automation"),
            Err(AutomationError::NotFound(_))
        ));
        let err = wait_for_helper(dir.path(), Duration::from_millis(1)).unwrap_err();
        assert!(err.to_string().contains("did not start"));
        let stopped_status = probe_cua_helper_status(dir.path());
        assert!(!stopped_status.running);
        assert_eq!(
            stopped_status.automation_permission,
            PermissionState::Unknown
        );
        assert!(!stopped_status.overlay_available);

        // Empty token / zero port endpoint is rejected without connecting.
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port: 0,
                token: String::new(),
                pid: 1,
                bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: false,
                screen_recording_granted: false,
                automation_permission: PermissionState::Unknown,
            },
        )
        .unwrap();
        assert!(CuaHelperClient::connect(dir.path()).is_none());

        remove_cua_helper_endpoint(dir.path());
        assert!(read_cua_helper_endpoint(dir.path()).is_none());
    }

    #[test]
    fn error_codec_and_delegation_policy_cover_all_branches() {
        let cases = [
            AutomationError::PermissionDenied("p".into()),
            AutomationError::PolicyDenied("pol".into()),
            AutomationError::Aborted("ab".into()),
            AutomationError::InvalidArgument("inv".into()),
            AutomationError::NotFound("nf".into()),
            AutomationError::Unsupported("uns".into()),
            AutomationError::ComputerUse("cu".into()),
        ];
        for err in &cases {
            let encoded = encode_helper_error(err);
            let decoded = decode_helper_error(&encoded);
            assert_eq!(
                std::mem::discriminant(err),
                std::mem::discriminant(&decoded)
            );
        }

        let dir = tempdir().unwrap();
        for op in ["state", "click", "screenshot"] {
            assert!(matches!(
                execute_on_helper(
                    dir.path(),
                    op,
                    &json!({}),
                    &AutomationConfig::default(),
                    &crate::computer::ComputerService::with_default_backend(
                        crate::policy::AbortSwitch::new()
                    )
                ),
                Err(AutomationError::PermissionDenied(_))
            ));
        }
    }

    #[test]
    fn client_handles_eof_dead_port_and_computer_service_status_includes_helper() {
        use crate::computer::{default_computer_backend, ComputerService};
        use crate::policy::{AbortSwitch, AppApprovalStore, AutomationScope};

        let dir = tempdir().unwrap();

        // EOF server closes immediately without replying.
        let eof_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let eof_port = eof_listener.local_addr().unwrap().port();
        let eof_thread = std::thread::spawn(move || {
            if let Ok((stream, _)) = eof_listener.accept() {
                drop(stream);
            }
        });
        let eof_client = CuaHelperClient::from_endpoint(CuaHelperEndpoint {
            port: eof_port,
            token: "tok".into(),
            pid: 1,
            bundle_id: CUA_HELPER_BUNDLE_ID.into(),
            protocol_version: CUA_HELPER_PROTOCOL_VERSION,
            accessibility_trusted: false,
            screen_recording_granted: false,
            automation_permission: PermissionState::Unknown,
        });
        assert!(eof_client.ping().is_err());
        let _ = eof_thread.join();

        // Dead port returns connect error cleanly.
        let dead_client = CuaHelperClient::from_endpoint(CuaHelperEndpoint {
            port: 1,
            token: "tok".into(),
            pid: 1,
            bundle_id: CUA_HELPER_BUNDLE_ID.into(),
            protocol_version: CUA_HELPER_PROTOCOL_VERSION,
            accessibility_trusted: false,
            screen_recording_granted: false,
            automation_permission: PermissionState::Unknown,
        });
        assert!(dead_client.ping().is_err());

        // launch_cua_helper_app returns running status immediately when mock helper is already alive.
        let fake_exe = dir.path().join("bifrost");
        std::fs::write(&fake_exe, b"#!/bin/sh\n").unwrap();
        install_cua_helper_app_in(dir.path(), &fake_exe, None, true).unwrap();
        let tok = "live-launch-tok".to_string();
        let (port, stop, handle) = spawn_mock_helper_server(tok.clone(), false);
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port,
                token: tok,
                pid: 4242,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: true,
                automation_permission: PermissionState::Granted,
            },
        )
        .unwrap();
        let launched = launch_cua_helper_app(dir.path()).expect("already running");
        assert!(launched.running);
        assert_eq!(launched.pid, Some(4242));

        // ComputerService with data_dir includes "helper" in status response.
        let svc = ComputerService::with_approvals_and_data_dir(
            default_computer_backend(),
            AbortSwitch::new(),
            AppApprovalStore::new(),
            dir.path().to_path_buf(),
        );
        let status = svc
            .execute_command(
                "status",
                &json!({ "verbose": true }),
                AutomationScope::Observe,
                &AutomationConfig::default(),
            )
            .expect("status");
        assert_eq!(status["helper"]["bundle_id"], CUA_HELPER_BUNDLE_ID);
        assert_eq!(status["helper"]["running"], true);

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();

        #[cfg(target_os = "macos")]
        {
            // Real ad-hoc codesign test on a real Mach-O binary (/usr/bin/true), no GUI launched.
            let sign_dir = tempdir().unwrap();
            let real_macho = Path::new("/usr/bin/true");
            if real_macho.is_file() {
                let installed = install_cua_helper_app(sign_dir.path(), real_macho)
                    .expect("install helper bundle");
                assert!(installed.installed);
                let bundle = PathBuf::from(&installed.app_path);
                codesign_helper_bundle(&bundle).expect("ad-hoc codesign helper bundle");
                assert!(is_helper_bundle_signed(&bundle));
            }
        }
    }

    #[test]
    fn helper_capture_request_serialization_rpc_and_fail_closed_routing() {
        let dir = tempdir().unwrap();
        let token = "cap-secret-token".to_string();
        let (port, stop, handle) = spawn_mock_helper_server(token.clone(), false);

        // Serialization defaults & full roundtrip.
        let default_req: HelperCaptureRequest = serde_json::from_value(json!({})).unwrap();
        assert_eq!(default_req.format, ScreenshotFormat::Jpeg);
        assert!(!default_req.all_displays);
        assert_eq!(default_req.max_width, None);
        assert!(default_req.blocked_window_ids.is_empty());

        let full_req = HelperCaptureRequest {
            window_id: Some(77),
            app: Some("Notes".into()),
            bundle_id: Some("com.apple.Notes".into()),
            display_index: Some(1),
            all_displays: false,
            format: ScreenshotFormat::Png,
            max_width: Some(1920),
            blocked_window_ids: vec![500],
            blocked_apps: vec!["1Password".into()],
            strict_app_window: true,
        };
        let encoded = serde_json::to_value(&full_req).unwrap();
        let decoded: HelperCaptureRequest = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, full_req);

        // Missing endpoint returns None cleanly.
        assert!(try_capture_screenshot_via_helper_inner(dir.path(), &default_req).is_none());

        let ep = CuaHelperEndpoint {
            port,
            token: token.clone(),
            pid: 4242,
            bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
            protocol_version: CUA_HELPER_PROTOCOL_VERSION,
            accessibility_trusted: true,
            screen_recording_granted: true,
            automation_permission: PermissionState::Granted,
        };
        write_cua_helper_endpoint(dir.path(), &ep).unwrap();

        let status = probe_cua_helper_status(dir.path());
        assert!(status.running);
        assert!(status.screencapturekit_available);

        // Legacy CuaHelperStatus without screencapturekit_available deserializes as false.
        let legacy_status: CuaHelperStatus = serde_json::from_value(json!({
            "installed": true,
            "app_path": dir.path().join(CUA_HELPER_APP_NAME).display().to_string(),
            "bundle_id": CUA_HELPER_BUNDLE_ID,
            "signed": true,
            "running": false,
            "pid": null,
            "accessibility_trusted": false,
            "screen_recording_granted": false,
            "overlay_available": false,
        }))
        .unwrap();
        assert!(!legacy_status.screencapturekit_available);

        let client = CuaHelperClient::connect(dir.path()).unwrap();
        let caps = client.capture_capabilities().unwrap();
        assert_eq!(caps["available"], true);
        assert_eq!(caps["screenshot_manager_available"], true);
        assert_eq!(caps["stream_available"], true);

        // Single-shot helper SCK capture preserves Retina coordinates and telemetry.
        let shot = try_capture_screenshot_via_helper_inner(dir.path(), &full_req)
            .expect("helper handled")
            .expect("shot ok");
        assert_eq!(shot.mime_type, "image/png");
        assert_eq!(shot.capture_method.as_deref(), Some("helper_sck"));
        assert_eq!(shot.width, Some(1920));
        assert_eq!(shot.height, Some(1080));
        assert_eq!(shot.logical_width, Some(960.0));
        assert_eq!(shot.scale_x, Some(2.0));
        assert_eq!(shot.redacted_window_count, Some(1));

        // Stream-cached helper SCK capture surfaces helper_sck_stream telemetry.
        let stream_req = HelperCaptureRequest {
            display_index: Some(2),
            ..Default::default()
        };
        let stream_shot = try_capture_screenshot_via_helper_inner(dir.path(), &stream_req)
            .expect("helper handled")
            .expect("stream shot ok");
        assert_eq!(
            stream_shot.capture_method.as_deref(),
            Some("helper_sck_stream")
        );

        // Fail-closed: PolicyDenied and NotFound propagate directly without falling back.
        let blocked_req = HelperCaptureRequest {
            window_id: Some(500),
            blocked_window_ids: vec![500],
            ..Default::default()
        };
        assert!(matches!(
            try_capture_screenshot_via_helper_inner(dir.path(), &blocked_req),
            Some(Err(AutomationError::PolicyDenied(_)))
        ));

        let missing_req = HelperCaptureRequest {
            app: Some("MissingApp".into()),
            strict_app_window: true,
            ..Default::default()
        };
        assert!(matches!(
            try_capture_screenshot_via_helper_inner(dir.path(), &missing_req),
            Some(Err(AutomationError::NotFound(_)))
        ));

        // Graceful fallback: Unsupported returns None so caller falls back locally.
        let fallback_req = HelperCaptureRequest {
            app: Some("ForceFallback".into()),
            ..Default::default()
        };
        assert!(try_capture_screenshot_via_helper_inner(dir.path(), &fallback_req).is_none());

        // Endpoint with screen_recording_granted=false re-checks live ping and succeeds.
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                screen_recording_granted: false,
                ..ep
            },
        )
        .unwrap();
        let rechecked = try_capture_screenshot_via_helper_inner(dir.path(), &default_req)
            .expect("live ping upgraded")
            .expect("shot ok");
        assert_eq!(rechecked.capture_method.as_deref(), Some("helper_sck"));

        // Invalid endpoint (port=0 / empty token) returns None without connecting.
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port: 0,
                token: String::new(),
                pid: 1,
                bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: false,
                screen_recording_granted: false,
                automation_permission: PermissionState::Unknown,
            },
        )
        .unwrap();
        assert!(try_capture_screenshot_via_helper_inner(dir.path(), &default_req).is_none());

        // Helper whose live ping reports screen_recording_granted=false returns None (graceful fallback).
        let no_sr_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let no_sr_port = no_sr_listener.local_addr().unwrap().port();
        let no_sr_thread = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = no_sr_listener.accept() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let _ = reader.read_line(&mut line);
                let resp = HelperRpcResponse::ok(json!({
                    "bundle_id": CUA_HELPER_BUNDLE_ID,
                    "pid": 4243,
                    "accessibility_trusted": true,
                    "screen_recording_granted": false,
                    "screencapturekit_available": true,
                }));
                let mut out = serde_json::to_string(&resp).unwrap();
                out.push('\n');
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            }
        });
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port: no_sr_port,
                token: "no-sr-tok".to_string(),
                pid: 4243,
                bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: false,
                automation_permission: PermissionState::Unknown,
            },
        )
        .unwrap();
        assert!(try_capture_screenshot_via_helper_inner(dir.path(), &default_req).is_none());
        let _ = no_sr_thread.join();

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
    }

    #[test]
    fn helper_protocol_version_parses_plist_endpoint_and_ping_with_legacy_v1_fallback() {
        let plist_v2 = render_helper_info_plist("0.0.223");
        assert!(plist_v2.contains("<key>BifrostHelperProtocolVersion</key>"));
        assert!(plist_v2.contains(&format!("<integer>{CUA_HELPER_PROTOCOL_VERSION}</integer>")));
        assert_eq!(
            parse_helper_protocol_version_from_plist(&plist_v2),
            CUA_HELPER_PROTOCOL_VERSION
        );

        let legacy_plist = "<plist><dict><key>CFBundleShortVersionString</key><string>0.0.221</string></dict></plist>";
        assert_eq!(
            parse_helper_protocol_version_from_plist(legacy_plist),
            CUA_HELPER_LEGACY_PROTOCOL_VERSION
        );

        let string_plist =
            "<plist><dict><key>BifrostHelperProtocolVersion</key><string>3</string></dict></plist>";
        assert_eq!(parse_helper_protocol_version_from_plist(string_plist), 3);

        let bad_plist = "<plist><dict><key>BifrostHelperProtocolVersion</key><integer>0</integer></dict></plist>";
        assert_eq!(
            parse_helper_protocol_version_from_plist(bad_plist),
            CUA_HELPER_LEGACY_PROTOCOL_VERSION
        );
        let unexpected_tag_plist =
            "<plist><dict><key>BifrostHelperProtocolVersion</key><true/></dict></plist>";
        assert_eq!(
            parse_helper_protocol_version_from_plist(unexpected_tag_plist),
            CUA_HELPER_LEGACY_PROTOCOL_VERSION
        );

        let bin_dir = tempfile::tempdir().unwrap();
        let bin_app = bin_dir.path().join(CUA_HELPER_APP_NAME);
        std::fs::create_dir_all(bin_app.join("Contents/MacOS")).unwrap();
        std::fs::write(
            bin_app
                .join("Contents/MacOS")
                .join(CUA_HELPER_EXECUTABLE_NAME),
            b"bin",
        )
        .unwrap();
        std::fs::write(bin_app.join("Contents/Info.plist"), [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(
            read_helper_bundle_protocol_version(&bin_app),
            Some(CUA_HELPER_LEGACY_PROTOCOL_VERSION)
        );

        // Legacy cua-helper.json without protocol_version deserializes as v1.
        let legacy_ep: CuaHelperEndpoint = serde_json::from_value(json!({
            "port": 1234,
            "token": "tok",
            "pid": 99,
            "bundle_id": CUA_HELPER_BUNDLE_ID,
            "accessibility_trusted": true,
            "screen_recording_granted": true,
        }))
        .unwrap();
        assert_eq!(
            legacy_ep.protocol_version,
            CUA_HELPER_LEGACY_PROTOCOL_VERSION
        );

        assert_eq!(
            helper_ping_protocol_version(&json!({"version": "0.0.221"})),
            CUA_HELPER_LEGACY_PROTOCOL_VERSION
        );
        assert_eq!(
            helper_ping_protocol_version(&json!({"protocol_version": 0})),
            CUA_HELPER_LEGACY_PROTOCOL_VERSION
        );
        assert_eq!(
            helper_ping_protocol_version(&json!({"protocol_version": 2})),
            2
        );
    }

    #[test]
    fn find_installed_helper_prefers_compatible_managed_copy_and_skips_stale_managed_for_bundled() {
        let dir = tempfile::tempdir().unwrap();
        let make_bundle = |root: &Path, plist: &str| {
            let app = root.join(CUA_HELPER_APP_NAME);
            std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            std::fs::write(
                app.join("Contents/MacOS").join(CUA_HELPER_EXECUTABLE_NAME),
                b"bin",
            )
            .unwrap();
            std::fs::write(app.join("Contents/Info.plist"), plist).unwrap();
            app
        };

        let managed_root = dir.path().join("managed");
        let bundled_root = dir.path().join("bundled");
        let legacy_plist = "<plist><dict><key>CFBundleShortVersionString</key><string>0.0.221</string></dict></plist>";
        let current_plist = render_helper_info_plist("0.0.223");

        // 1. Both managed and bundled satisfy protocol v2 -> managed wins to preserve TCC.
        let managed = make_bundle(&managed_root, &current_plist);
        let bundled = make_bundle(&bundled_root, &current_plist);
        assert_eq!(
            find_installed_cua_helper_app_in(&[managed.clone(), bundled.clone()]),
            Some(managed.clone())
        );

        // 2. Managed is legacy v1 while bundled satisfies v2 -> bundled wins.
        std::fs::write(managed.join("Contents/Info.plist"), legacy_plist).unwrap();
        assert_eq!(
            find_installed_cua_helper_app_in(&[managed.clone(), bundled.clone()]),
            Some(bundled.clone())
        );

        // 3. Only legacy v1 exists -> falls back to legacy bundle and probe marks upgrade_required.
        assert_eq!(
            find_installed_cua_helper_app_in(std::slice::from_ref(&managed)),
            Some(managed.clone())
        );
        let status = probe_cua_helper_status_with_path(dir.path(), Some(managed));
        assert!(status.installed);
        assert!(!status.running);
        assert_eq!(
            status.protocol_version,
            Some(CUA_HELPER_LEGACY_PROTOCOL_VERSION)
        );
        assert_eq!(
            status.required_protocol_version,
            CUA_HELPER_PROTOCOL_VERSION
        );
        assert!(status.upgrade_required);
    }

    #[test]
    fn should_restart_running_helper_checks_permissions_and_protocol_version_not_pkg_version() {
        // Matching current version (or newer) with compatible protocol_version and granted
        // permissions must NOT restart (idempotent, preserves macOS TCC grants).
        assert!(!should_restart_running_helper(
            &json!({
                "accessibility_trusted": true,
                "screen_recording_granted": true,
                "version": env!("CARGO_PKG_VERSION"),
                "protocol_version": CUA_HELPER_PROTOCOL_VERSION,
            }),
            CUA_HELPER_PROTOCOL_VERSION
        ));
        // Older semver (e.g. 0.0.226 < current) with compatible protocol_version must NOT
        // restart so ad-hoc TCC grants survive routine CLI upgrades.
        assert!(!should_restart_running_helper(
            &json!({
                "accessibility_trusted": true,
                "screen_recording_granted": true,
                "version": "0.0.226",
                "protocol_version": CUA_HELPER_PROTOCOL_VERSION,
            }),
            CUA_HELPER_PROTOCOL_VERSION
        ));
        assert!(!should_restart_running_helper(
            &json!({
                "accessibility_trusted": true,
                "screen_recording_granted": true,
                "version": "0.0.999",
                "protocol_version": CUA_HELPER_PROTOCOL_VERSION + 1,
            }),
            CUA_HELPER_PROTOCOL_VERSION
        ));
        // Missing Screen Recording or Accessibility triggers smooth same-binary restart to refresh TCC cache.
        assert!(should_restart_running_helper(
            &json!({
                "accessibility_trusted": true,
                "screen_recording_granted": false,
                "version": "0.0.223",
                "protocol_version": CUA_HELPER_PROTOCOL_VERSION,
            }),
            CUA_HELPER_PROTOCOL_VERSION
        ));
        assert!(should_restart_running_helper(
            &json!({
                "accessibility_trusted": false,
                "screen_recording_granted": true,
                "version": "0.0.223",
                "protocol_version": CUA_HELPER_PROTOCOL_VERSION,
            }),
            CUA_HELPER_PROTOCOL_VERSION
        ));
        // Older or missing protocol_version (<=0.0.221 legacy v1) triggers restart.
        assert!(should_restart_running_helper(
            &json!({
                "accessibility_trusted": true,
                "screen_recording_granted": true,
                "version": "0.0.223",
                "protocol_version": CUA_HELPER_LEGACY_PROTOCOL_VERSION,
            }),
            CUA_HELPER_PROTOCOL_VERSION
        ));
        assert!(should_restart_running_helper(
            &json!({
                "accessibility_trusted": true,
                "screen_recording_granted": true,
                "version": "0.0.221",
            }),
            CUA_HELPER_PROTOCOL_VERSION
        ));
    }

    #[test]
    fn refresh_cua_helper_after_upgrade_reuses_compatible_helper_and_refreshes_only_when_abi_lags()
    {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("bifrost");
        #[cfg(target_os = "macos")]
        std::fs::copy("/usr/bin/true", &exe).unwrap();
        #[cfg(not(target_os = "macos"))]
        std::fs::write(&exe, b"exe").unwrap();

        // 1. Not installed and not running -> Ok(None) without creating any bundle.
        assert!(refresh_cua_helper_after_upgrade(dir.path(), &exe)
            .unwrap()
            .is_none());
        let managed = dir.path().join("helpers").join(CUA_HELPER_APP_NAME);
        assert!(!managed.exists());

        // 2. Managed copy already satisfies CUA_HELPER_PROTOCOL_VERSION -> strictly reused
        //    without overwriting or re-signing (preserve sentinel marker inside bundle).
        let _ = install_cua_helper_app(dir.path(), &exe).unwrap();
        let sentinel = managed.join("Contents/Resources/tcc-preserve-marker");
        std::fs::write(&sentinel, b"keep-cdhash").unwrap();
        let reused = refresh_cua_helper_after_upgrade(dir.path(), &exe)
            .unwrap()
            .expect("compatible managed helper should return Reused");
        assert!(
            matches!(reused, CuaHelperUpgradeAction::Reused(ref st) if st.installed && !st.upgrade_required)
        );
        assert!(
            sentinel.exists(),
            "compatible helper bundle must not be overwritten or re-signed"
        );

        // 3. Managed copy downgraded to legacy v1 Info.plist -> ABI mismatch triggers refresh.
        std::fs::write(
            managed.join("Contents/Info.plist"),
            "<plist><dict><key>CFBundleShortVersionString</key><string>0.0.221</string></dict></plist>",
        )
        .unwrap();
        let refreshed = refresh_cua_helper_after_upgrade(dir.path(), &exe)
            .unwrap()
            .expect("legacy v1 managed helper must be refreshed");
        assert!(
            matches!(refreshed, CuaHelperUpgradeAction::Refreshed(ref st) if st.installed && !st.upgrade_required)
        );
        assert!(
            !sentinel.exists(),
            "stale v1 bundle should be replaced cleanly when protocol_version lags"
        );
        assert_eq!(
            read_helper_bundle_protocol_version(&managed),
            Some(CUA_HELPER_PROTOCOL_VERSION)
        );

        let spawn_mock_ping = |pid: u32, sr_granted: bool, proto: Option<u32>| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_c = stop.clone();
            let data_dir_c = dir.path().to_path_buf();
            let handle = std::thread::spawn(move || {
                while !stop_c.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                            let mut line = String::new();
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                                let is_shutdown =
                                    serde_json::from_str::<HelperRpcRequest>(line.trim())
                                        .is_ok_and(|req| req.method == "shutdown");
                                let resp = if is_shutdown {
                                    remove_cua_helper_endpoint(&data_dir_c);
                                    stop_c.store(true, Ordering::SeqCst);
                                    HelperRpcResponse::ok(json!({ "stopping": true }))
                                } else {
                                    let mut payload = json!({
                                        "bundle_id": CUA_HELPER_BUNDLE_ID,
                                        "version": env!("CARGO_PKG_VERSION"),
                                        "pid": pid,
                                        "accessibility_trusted": true,
                                        "screen_recording_granted": sr_granted,
                                    });
                                    if let Some(p) = proto {
                                        payload["protocol_version"] = json!(p);
                                    }
                                    HelperRpcResponse::ok(payload)
                                };
                                let mut out = serde_json::to_string(&resp).unwrap();
                                out.push('\n');
                                let _ = stream.write_all(out.as_bytes());
                                let _ = stream.flush();
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            (port, stop, handle)
        };

        // 4. Running helper with compatible protocol_version + granted perms -> Reused even when
        //    its reported Bifrost version string differs from CARGO_PKG_VERSION.
        let (port, stop, srv) = spawn_mock_ping(9876, true, Some(CUA_HELPER_PROTOCOL_VERSION));
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port,
                token: "launch-tok".into(),
                pid: 9876,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: true,
                automation_permission: PermissionState::Granted,
            },
        )
        .unwrap();
        let st = launch_cua_helper_app(dir.path()).unwrap();
        assert!(st.installed && st.running && !st.upgrade_required);
        assert_eq!(st.protocol_version, Some(CUA_HELPER_PROTOCOL_VERSION));
        let outcome = refresh_cua_helper_after_upgrade(dir.path(), &exe)
            .unwrap()
            .expect("running compatible helper reused");
        assert!(matches!(outcome, CuaHelperUpgradeAction::Reused(_)));
        stop.store(true, Ordering::SeqCst);
        let _ = srv.join();

        // 5. Running legacy v1 helper (no protocol_version in ping) with compatible managed bundle
        //    on disk -> restarts unmodified bundle without overwriting it.
        std::fs::write(&sentinel, b"keep-existing-v2").unwrap();
        let (port, stop, srv) = spawn_mock_ping(9877, true, None);
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port,
                token: "legacy-tok".into(),
                pid: 9877,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_LEGACY_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: true,
                automation_permission: PermissionState::Granted,
            },
        )
        .unwrap();
        let probed = probe_cua_helper_status(dir.path());
        assert_eq!(
            probed.protocol_version,
            Some(CUA_HELPER_LEGACY_PROTOCOL_VERSION)
        );
        assert!(probed.upgrade_required);
        let outcome = refresh_cua_helper_after_upgrade(dir.path(), &exe)
            .unwrap()
            .expect("running legacy process should refresh");
        assert!(matches!(outcome, CuaHelperUpgradeAction::Refreshed(_)));
        assert!(
            sentinel.exists(),
            "compatible disk bundle was not overwritten"
        );
        stop.store(true, Ordering::SeqCst);
        let _ = srv.join();

        // 6. Non-managed running helper: compatible -> Reused without creating managed copy.
        std::fs::remove_dir_all(&managed).unwrap();
        let (port, stop, srv) = spawn_mock_ping(9878, true, Some(CUA_HELPER_PROTOCOL_VERSION));
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port,
                token: "non-managed-tok".into(),
                pid: 9878,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: true,
                automation_permission: PermissionState::Granted,
            },
        )
        .unwrap();
        let outcome = refresh_cua_helper_after_upgrade(dir.path(), &exe)
            .unwrap()
            .expect("non-managed compatible helper reused");
        assert!(matches!(outcome, CuaHelperUpgradeAction::Reused(_)));
        assert!(!managed.exists());

        // 7. Running helper below required protocol refreshes into the single canonical managed
        //    directory `data_dir/helpers/Bifrost Computer Use.app` (never switching runtime dir).
        let outcome_upgrade = refresh_cua_helper_after_upgrade_with_candidates(
            dir.path(),
            &exe,
            CUA_HELPER_PROTOCOL_VERSION + 1,
            &[],
        )
        .unwrap()
        .expect("outdated running helper refreshed into managed helpers dir");
        assert!(matches!(
            outcome_upgrade,
            CuaHelperUpgradeAction::Refreshed(ref st)
                if st.app_path == managed.display().to_string()
        ));
        assert!(managed.exists());
        stop.store(true, Ordering::SeqCst);
        let _ = srv.join();

        // 8. ensure_cua_helper_app reuses a compatible managed bundle on repeat calls and only
        //    replaces when protocol lags or force=true.
        let keep = managed.join("Contents/Resources/ensure-sentinel");
        std::fs::write(&keep, b"preserve").unwrap();
        let reused_install = install_cua_helper_app(dir.path(), &exe).unwrap();
        assert!(reused_install.installed && !reused_install.upgrade_required);
        assert!(
            keep.exists(),
            "repeat install_cua_helper_app must reuse compatible bundle"
        );
        let forced = ensure_cua_helper_app(dir.path(), &exe, false, true).unwrap();
        assert!(forced.installed);
        assert!(!keep.exists(), "force=true must replace the managed bundle");

        // 9. launch_cua_helper_app auto-releases into data_dir/helpers/ when missing.
        let empty_dir = tempfile::tempdir().unwrap();
        let auto_launched = launch_cua_helper_app(empty_dir.path()).unwrap();
        assert!(auto_launched.installed);
        assert_eq!(
            auto_launched.app_path,
            managed_cua_helper_app_path(empty_dir.path())
                .display()
                .to_string()
        );

        // 10. ensure_cua_helper_app and launch_cua_helper_app reuse an already-running
        //     protocol-compatible helper (with and without managed bundle on disk).
        let live_dir = tempfile::tempdir().unwrap();
        let (port_l, stop_l, srv_l) =
            spawn_mock_ping(9880, true, Some(CUA_HELPER_PROTOCOL_VERSION));
        write_cua_helper_endpoint(
            live_dir.path(),
            &CuaHelperEndpoint {
                port: port_l,
                token: "live-reuse-tok".into(),
                pid: 9880,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: true,
                automation_permission: PermissionState::Granted,
            },
        )
        .unwrap();
        let st_no_launch = ensure_cua_helper_app(live_dir.path(), &exe, false, false).unwrap();
        assert!(st_no_launch.running);
        let st_with_launch = ensure_cua_helper_app(live_dir.path(), &exe, true, false).unwrap();
        assert!(st_with_launch.running);
        let st_launch_only = launch_cua_helper_app(live_dir.path()).unwrap();
        assert!(st_launch_only.running);
        assert!(!managed_cua_helper_app_path(live_dir.path()).exists());
        // Now install managed bundle too and verify ensure(launch=true, force=false) reuses it.
        let _ = install_cua_helper_app_in(live_dir.path(), &exe, None, true).unwrap();
        let st_managed_live = ensure_cua_helper_app(live_dir.path(), &exe, true, false).unwrap();
        assert!(st_managed_live.running && st_managed_live.installed);
        stop_l.store(true, Ordering::SeqCst);
        let _ = srv_l.join();
    }

    #[test]
    fn exec_status_prefers_helper_frontmost_app_and_falls_back_when_legacy_ping_omits_it() {
        use crate::computer::coverage_tests::CovMockBackend;
        use crate::computer::{AppSummary, ComputerService};
        use crate::policy::{AbortSwitch, AutomationScope};

        let dir = tempfile::tempdir().unwrap();
        let mock_backend = Arc::new(CovMockBackend::new());
        // Simulate a stale CLI/worker NSWorkspace snapshot stuck on loginwindow.
        *mock_backend.frontmost.write() = Some(AppSummary {
            id: "com.apple.loginwindow".into(),
            name: "loginwindow".into(),
            pid: 100,
            active: true,
        });
        let svc = ComputerService::new(mock_backend.clone(), AbortSwitch::new())
            .with_data_dir(dir.path().to_path_buf());
        let cfg = AutomationConfig::default();

        // Spawn mock helper whose ping reports live Finder frontmost_app.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let send_frontmost = Arc::new(AtomicBool::new(true));
        let stop_c = stop.clone();
        let send_fm_c = send_frontmost.clone();
        let srv = std::thread::spawn(move || {
            while !stop_c.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut line = String::new();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        if reader.read_line(&mut line).unwrap_or(0) > 0 {
                            let mut body = json!({
                                "bundle_id": CUA_HELPER_BUNDLE_ID,
                                "protocol_version": CUA_HELPER_PROTOCOL_VERSION,
                                "pid": 7777,
                                "accessibility_trusted": true,
                                "screen_recording_granted": true,
                                "automation_permission": "granted",
                            });
                            if send_fm_c.load(Ordering::SeqCst) {
                                body["frontmost_app"] = json!({
                                    "id": "com.apple.finder",
                                    "name": "Finder",
                                    "pid": 1257,
                                    "active": true,
                                });
                            }
                            let resp = HelperRpcResponse::ok(body);
                            let mut out = serde_json::to_string(&resp).unwrap();
                            out.push('\n');
                            let _ = stream.write_all(out.as_bytes());
                            let _ = stream.flush();
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port,
                token: "fm-tok".into(),
                pid: 7777,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: true,
                automation_permission: PermissionState::Granted,
            },
        )
        .unwrap();

        // 1. Live helper frontmost_app overrides stale local backend frontmost_app.
        let status_live = svc
            .execute_command("status", &json!({}), AutomationScope::Observe, &cfg)
            .unwrap();
        assert_eq!(status_live["frontmost_app"]["id"], "com.apple.finder");
        assert_eq!(status_live["frontmost_app"]["name"], "Finder");
        assert_eq!(status_live["frontmost_app"]["pid"], 1257);

        // 2. Legacy helper omitting frontmost_app falls back cleanly to local backend.
        send_frontmost.store(false, Ordering::SeqCst);
        let status_legacy = svc
            .execute_command("status", &json!({}), AutomationScope::Observe, &cfg)
            .unwrap();
        assert_eq!(
            status_legacy["frontmost_app"]["id"],
            "com.apple.loginwindow"
        );
        assert_eq!(status_legacy["frontmost_app"]["pid"], 100);

        stop.store(true, Ordering::SeqCst);
        let _ = srv.join();
    }
}
