use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{AutomationConfig, AutomationError, Result};
use crate::permissions::{require_permission_settings_url, PermissionState};

pub const CUA_HELPER_APP_NAME: &str = "Bifrost Computer Use.app";
pub const CUA_HELPER_EXECUTABLE_NAME: &str = "BifrostComputerUse";
pub const CUA_HELPER_BUNDLE_ID: &str = "com.bifrost.computer-use";

const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const OVERLAY_READ_TIMEOUT: Duration = Duration::from_millis(300);
const CUA_READ_TIMEOUT: Duration = Duration::from_secs(15);
const PERMISSION_READ_TIMEOUT: Duration = Duration::from_secs(30);

fn default_unknown_permission_state() -> PermissionState {
    PermissionState::Unknown
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuaHelperEndpoint {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub bundle_id: String,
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
    pub accessibility_trusted: bool,
    pub screen_recording_granted: bool,
    #[serde(default = "default_unknown_permission_state")]
    pub automation_permission: PermissionState,
    pub overlay_available: bool,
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

pub fn cua_helper_search_paths(data_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(bundled) = bundled_helper_from_exe(&exe) {
            out.push(bundled);
        }
    }
    out.push(data_dir.join("helpers").join(CUA_HELPER_APP_NAME));
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        out.push(home.join("Applications").join(CUA_HELPER_APP_NAME));
    }
    out.push(PathBuf::from("/Applications/Bifrost.app/Contents/Helpers").join(CUA_HELPER_APP_NAME));
    out.push(PathBuf::from("/Applications").join(CUA_HELPER_APP_NAME));
    out
}

pub fn find_installed_cua_helper_app_in(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|p| is_valid_helper_bundle(p))
        .cloned()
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

    let exe_dst = macos_dir.join(CUA_HELPER_EXECUTABLE_NAME);
    std::fs::copy(bifrost_exe, &exe_dst)?;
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

pub fn install_cua_helper_app(data_dir: &Path, bifrost_exe: &Path) -> Result<CuaHelperStatus> {
    install_cua_helper_app_in(data_dir, bifrost_exe, None, false)
}

pub fn launch_cua_helper_app(data_dir: &Path) -> Result<CuaHelperStatus> {
    let app_path = find_installed_cua_helper_app(data_dir).ok_or_else(|| {
        AutomationError::NotFound(format!(
            "{CUA_HELPER_APP_NAME} is not installed; run `bifrost remote setup --install-helper` first"
        ))
    })?;

    if let Some(client) = CuaHelperClient::connect(data_dir) {
        if client.ping().is_ok() {
            return Ok(probe_cua_helper_status_with_path(data_dir, Some(app_path)));
        }
    }

    if cfg!(test) || std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1") {
        return Ok(probe_cua_helper_status_with_path(data_dir, Some(app_path)));
    }

    #[cfg(target_os = "macos")]
    {
        use std::process::{Command, Stdio};

        let status = Command::new("open")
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

        for _ in 0..20 {
            if let Some(client) = CuaHelperClient::connect(data_dir) {
                if client.ping().is_ok() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(probe_cua_helper_status_with_path(data_dir, Some(app_path)))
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

        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            return Err(AutomationError::ComputerUse(
                "CUA helper closed connection before replying".to_string(),
            ));
        }

        let resp: HelperRpcResponse = serde_json::from_str(line.trim())?;
        if resp.ok {
            Ok(resp.result.unwrap_or(Value::Null))
        } else {
            Err(decode_helper_error(
                resp.error.as_deref().unwrap_or("unknown CUA helper error"),
            ))
        }
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_with_timeout(method, params, CUA_READ_TIMEOUT)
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
            json!({ "permission_id": permission_id }),
            PERMISSION_READ_TIMEOUT,
        )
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

pub fn probe_cua_helper_status_with_path(
    data_dir: &Path,
    installed_path: Option<PathBuf>,
) -> CuaHelperStatus {
    let installed = installed_path
        .as_deref()
        .is_some_and(is_valid_helper_bundle);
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
            let ax = ping
                .get("accessibility_trusted")
                .and_then(Value::as_bool)
                .unwrap_or(client.endpoint.accessibility_trusted);
            let sr = ping
                .get("screen_recording_granted")
                .and_then(Value::as_bool)
                .unwrap_or(client.endpoint.screen_recording_granted);
            let automation_permission = ping
                .get("automation_permission")
                .cloned()
                .and_then(|v| serde_json::from_value::<PermissionState>(v).ok())
                .unwrap_or(client.endpoint.automation_permission);
            return CuaHelperStatus {
                installed,
                app_path,
                bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
                signed,
                running: true,
                pid,
                accessibility_trusted: ax,
                screen_recording_granted: sr,
                automation_permission,
                overlay_available: true,
            };
        }
    }

    CuaHelperStatus {
        installed,
        app_path,
        bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
        signed,
        running: false,
        pid: None,
        accessibility_trusted: false,
        screen_recording_granted: false,
        automation_permission: PermissionState::Unknown,
        overlay_available: false,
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
    let url = require_permission_settings_url(permission_id)?;
    let client = CuaHelperClient::connect(data_dir).ok_or_else(|| {
        AutomationError::NotFound(format!(
            "{CUA_HELPER_APP_NAME} helper is not running; install and launch it first"
        ))
    })?;
    let resp = client.open_permission_settings(permission_id)?;
    Ok(resp
        .get("opened_url")
        .and_then(Value::as_str)
        .unwrap_or(url)
        .to_string())
}

/// Decides whether `op` should be delegated to the running `Bifrost Computer Use.app` helper
/// when the local process lacks required macOS TCC permissions that the helper holds.
pub fn should_delegate_to_helper(
    op: &str,
    args: &Value,
    local_accessibility: bool,
    local_screen_recording: bool,
    helper_accessibility: bool,
    helper_screen_recording: bool,
) -> bool {
    if matches!(
        op,
        "status" | "abort" | "batch" | "approve_app" | "deny_app" | "clear_app_approval"
    ) {
        return false;
    }
    if op == "screenshot" {
        return !local_screen_recording && helper_screen_recording;
    }
    if op == "state" {
        let wants_shot = args
            .get("include_screenshot")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let needs_ax = !local_accessibility && helper_accessibility;
        let needs_sr = wants_shot && !local_screen_recording && helper_screen_recording;
        return needs_ax || needs_sr;
    }
    !local_accessibility && helper_accessibility
}

/// Attempts macOS TCC delegation to `Bifrost Computer Use.app` if local permissions are missing
/// and a trusted helper instance is reachable at `data_dir`.
#[cfg(target_os = "macos")]
pub fn try_delegate_cua_to_helper(
    data_dir: &Path,
    op: &str,
    args: &Value,
    config: &AutomationConfig,
) -> Option<Result<Value>> {
    if cfg!(test) {
        return None;
    }
    let local_ax = crate::permissions::macos_is_accessibility_trusted();
    let local_sr = crate::permissions::macos_has_screen_recording_permission();
    if local_ax && local_sr {
        return None;
    }
    let client = CuaHelperClient::connect(data_dir)?;
    let ping = client.ping().ok();
    let helper_ax = ping
        .as_ref()
        .and_then(|v| v.get("accessibility_trusted"))
        .and_then(Value::as_bool)
        .unwrap_or(client.endpoint.accessibility_trusted);
    let helper_sr = ping
        .as_ref()
        .and_then(|v| v.get("screen_recording_granted"))
        .and_then(Value::as_bool)
        .unwrap_or(client.endpoint.screen_recording_granted);

    if should_delegate_to_helper(op, args, local_ax, local_sr, helper_ax, helper_sr) {
        Some(client.execute_cua_with_config(op, args, config))
    } else {
        None
    }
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
    ) -> (u16, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock helper");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();

        let handle = std::thread::spawn(move || {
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
                                    "pid": 4242,
                                    "accessibility_trusted": true,
                                    "screen_recording_granted": true,
                                    "automation_permission": "granted",
                                    "overlay_visible": true,
                                    "aborted": aborted,
                                })),
                                "permissions.request" => {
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
                                    if op == "fail_perm" {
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
                                "abort.poll" => {
                                    HelperRpcResponse::ok(json!({ "aborted": aborted }))
                                }
                                "abort.reset" => {
                                    aborted = false;
                                    HelperRpcResponse::ok(json!({ "aborted": false }))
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
        });
        (port, stop, handle)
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
    fn client_rpc_roundtrip_token_validation_and_probe_status() {
        let dir = tempdir().unwrap();
        let token = "secret-helper-token".to_string();
        let (port, stop, handle) = spawn_mock_helper_server(token.clone());

        let ep = CuaHelperEndpoint {
            port,
            token: token.clone(),
            pid: 4242,
            bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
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
        let live_status = probe_cua_helper_status(dir.path());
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

        // Control/meta ops never delegate.
        assert!(!should_delegate_to_helper(
            "status",
            &json!({}),
            false,
            false,
            true,
            true
        ));
        assert!(!should_delegate_to_helper(
            "batch",
            &json!({}),
            false,
            false,
            true,
            true
        ));
        // Screenshot delegates only when local lacks SR and helper has SR.
        assert!(should_delegate_to_helper(
            "screenshot",
            &json!({}),
            true,
            false,
            false,
            true
        ));
        assert!(!should_delegate_to_helper(
            "screenshot",
            &json!({}),
            false,
            true,
            true,
            true
        ));
        // State with include_screenshot delegates if either AX or SR is missing locally.
        assert!(should_delegate_to_helper(
            "state",
            &json!({"include_screenshot": true}),
            true,
            false,
            false,
            true
        ));
        assert!(!should_delegate_to_helper(
            "state",
            &json!({"include_screenshot": false}),
            true,
            false,
            false,
            true
        ));
        // Click delegates when local lacks AX and helper has AX.
        assert!(should_delegate_to_helper(
            "click",
            &json!({}),
            false,
            true,
            true,
            false
        ));
        assert!(!should_delegate_to_helper(
            "click",
            &json!({}),
            true,
            false,
            true,
            true
        ));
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
        let (port, stop, handle) = spawn_mock_helper_server(tok.clone());
        write_cua_helper_endpoint(
            dir.path(),
            &CuaHelperEndpoint {
                port,
                token: tok,
                pid: 4242,
                bundle_id: CUA_HELPER_BUNDLE_ID.into(),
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
}
