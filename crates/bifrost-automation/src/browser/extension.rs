use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::browser::discovery::CdpTargetInfo;
use crate::config::{AutomationError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

pub const BIFROST_NATIVE_HOST_NAME: &str = "com.bifrost.browserhost";
pub const CODEX_NATIVE_HOST_NAME: &str = "com.openai.codexextension";
pub const BIFROST_EXTENSION_ID: &str = "cblkmjdalimhfdnhdlcgglookeejlflo";
pub const BIFROST_EXTENSION_VERSION: &str = "1.0.0";
pub const CODEX_EXTENSION_IDS: &[&str] = &[
    "hehggadaopoacecdllhhajmbjkdcmajg",
    "odlomjlbamekndcpllcnffbgeohgkmjh",
];
pub const CHROME_STORE_CODEX_URL: &str =
    "https://chromewebstore.google.com/detail/chatgpt/hehggadaopoacecdllhhajmbjkdcmajg";
pub const EDGE_ADDONS_CODEX_URL: &str =
    "https://microsoftedge.microsoft.com/addons/detail/odlomjlbamekndcpllcnffbgeohgkmjh";

pub const MAX_NATIVE_READ_BYTES: usize = 16 * 1024 * 1024;
/// Chrome Native Messaging enforces a hard 1 MiB single-frame limit for Host -> Extension writes.
pub const MAX_HOST_TO_EXTENSION_MSG_BYTES: usize = 1024 * 1024;
pub const DEFAULT_BRIDGE_CALL_TIMEOUT: Duration = Duration::from_secs(15);
pub const MIN_BRIDGE_CALL_TIMEOUT: Duration = Duration::from_millis(50);
pub const MAX_BRIDGE_CALL_TIMEOUT: Duration = Duration::from_secs(120);
pub const MAX_HOST_TAB_EVENTS: usize = 200;
const EXTENSION_MANIFEST_JSON: &str = include_str!("../../assets/browser-extension/manifest.json");
const EXTENSION_BACKGROUND_JS: &str = include_str!("../../assets/browser-extension/background.js");
const EXTENSION_README_TXT: &str = include_str!("../../assets/browser-extension/README.txt");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeProtocolMode {
    Bifrost,
    CodexCompat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeEndpointFile {
    pub port: u16,
    pub token: String,
    pub mode: BridgeProtocolMode,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_version: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CodexBackupRecord {
    #[serde(default)]
    pub original_manifests: HashMap<String, String>,
    #[serde(default)]
    pub upstream_host_path: Option<String>,
    /// Windows HKCU Native Messaging Host `(Default)` registry values captured prior to enabling
    /// Codex compat mode (`Some(path)` restores the previous value; `None` deletes the key on restore).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub original_registry_values: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtensionBridgeStatus {
    pub bifrost_extension_id: String,
    pub bifrost_extension_dir: String,
    pub bifrost_extension_extracted: bool,
    pub bifrost_native_host_registered: bool,
    pub codex_extension_installed: bool,
    pub codex_compat_enabled: bool,
    pub codex_backup_exists: bool,
    pub bridge_connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_mode: Option<BridgeProtocolMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_host_version: Option<String>,
    #[serde(default)]
    pub host_version_mismatch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_version_warning: Option<String>,
    pub recommended_action: String,
    pub chrome_store_codex_url: String,
    pub edge_addons_codex_url: String,
}

pub fn bifrost_extension_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-extension")
}

pub fn bridge_endpoint_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("browser-host.json")
}

pub fn host_session_id_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("browser-host-session-id")
}

/// Persists a stable CodexCompat `session_id` per `data_dir` so `browser-host` restarts
/// retain ownership of previously leased tabs instead of orphaning them with `ownership_conflict`.
pub(crate) fn load_or_create_host_session_id(data_dir: &Path) -> String {
    let path = host_session_id_file_path(data_dir);
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&path, &id).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
    id
}

pub fn codex_backup_file_path(data_dir: &Path) -> PathBuf {
    data_dir
        .join("backups")
        .join("codex-native-host-backup.json")
}

pub fn native_messaging_host_dirs() -> Vec<(String, PathBuf)> {
    if let Some(override_dir) = std::env::var_os("BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    {
        return vec![("test".to_string(), override_dir)];
    }
    let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    #[cfg(target_os = "macos")]
    {
        let base = home.join("Library/Application Support");
        vec![
            (
                "chrome".to_string(),
                base.join("Google/Chrome/NativeMessagingHosts"),
            ),
            (
                "edge".to_string(),
                base.join("Microsoft Edge/NativeMessagingHosts"),
            ),
            (
                "chromium".to_string(),
                base.join("Chromium/NativeMessagingHosts"),
            ),
            (
                "brave".to_string(),
                base.join("BraveSoftware/Brave-Browser/NativeMessagingHosts"),
            ),
        ]
    }
    #[cfg(target_os = "linux")]
    {
        let cfg = home.join(".config");
        vec![
            (
                "chrome".to_string(),
                cfg.join("google-chrome/NativeMessagingHosts"),
            ),
            (
                "edge".to_string(),
                cfg.join("microsoft-edge/NativeMessagingHosts"),
            ),
            (
                "chromium".to_string(),
                cfg.join("chromium/NativeMessagingHosts"),
            ),
            (
                "brave".to_string(),
                cfg.join("BraveSoftware/Brave-Browser/NativeMessagingHosts"),
            ),
        ]
    }
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        vec![
            (
                "chrome".to_string(),
                local
                    .join("Google")
                    .join("Chrome")
                    .join("User Data")
                    .join("NativeMessagingHosts"),
            ),
            (
                "edge".to_string(),
                local
                    .join("Microsoft")
                    .join("Edge")
                    .join("User Data")
                    .join("NativeMessagingHosts"),
            ),
        ]
    }
}

/// Abstraction over Windows HKCU Native Messaging Host registry operations.
/// On Windows, `WindowsHkcuRegistry` uses `winreg` against `HKEY_CURRENT_USER`; on all platforms,
/// unit tests can inject a mock registry store to exercise registration, verification, error
/// propagation, Codex compat switching, and restoration deterministically.
pub trait NativeHostRegistry: Send + Sync {
    fn read_default_value(&self, subkey: &str) -> Result<Option<String>>;
    fn write_default_value(&self, subkey: &str, value: &str) -> Result<()>;
    fn delete_key(&self, subkey: &str) -> Result<bool>;
}

/// Maps a Chromium browser key (`"edge"`, `"chrome"`) and Native Messaging Host name to its
/// Windows `HKCU` registry subkey path. Returns `None` for non-Windows/test override keys.
pub fn windows_native_host_registry_subkey(browser: &str, host_name: &str) -> Option<String> {
    let vendor_prefix = match browser.to_ascii_lowercase().as_str() {
        "edge" => r"Software\Microsoft\Edge\NativeMessagingHosts",
        "chrome" => r"Software\Google\Chrome\NativeMessagingHosts",
        _ => return None,
    };
    Some(format!(r"{vendor_prefix}\{host_name}"))
}

pub(crate) fn normalize_registry_manifest_path(path: &Path) -> String {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    abs.display().to_string()
}

pub(crate) fn paths_equivalent_for_registry(reg_value: &str, expected: &Path) -> bool {
    let reg_trimmed = reg_value.trim().trim_matches('"').trim();
    if reg_trimmed.is_empty() {
        return false;
    }
    let expected_norm = normalize_registry_manifest_path(expected).replace('/', "\\");
    let reg_norm = reg_trimmed.replace('/', "\\");
    reg_norm.eq_ignore_ascii_case(&expected_norm)
}

#[cfg(target_os = "windows")]
pub struct WindowsHkcuRegistry;

#[cfg(target_os = "windows")]
impl NativeHostRegistry for WindowsHkcuRegistry {
    fn read_default_value(&self, subkey: &str) -> Result<Option<String>> {
        use winreg::enums::{HKEY_CURRENT_USER, KEY_READ};
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match hkcu.open_subkey_with_flags(subkey, KEY_READ) {
            Ok(key) => match key.get_value::<String, _>("") {
                Ok(val) => Ok(Some(val)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(AutomationError::Io(e)),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(AutomationError::Io(e)),
        }
    }

    fn write_default_value(&self, subkey: &str, value: &str) -> Result<()> {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu.create_subkey(subkey)?;
        key.set_value("", &value)?;
        Ok(())
    }

    fn delete_key(&self, subkey: &str) -> Result<bool> {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        match hkcu.delete_subkey_all(subkey) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(AutomationError::Io(e)),
        }
    }
}

pub(crate) fn default_native_host_registry() -> Option<&'static dyn NativeHostRegistry> {
    #[cfg(target_os = "windows")]
    {
        Some(&WindowsHkcuRegistry)
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

fn write_and_verify_registry_manifest(
    registry: &dyn NativeHostRegistry,
    subkey: &str,
    manifest_path: &Path,
) -> Result<()> {
    let abs_path = normalize_registry_manifest_path(manifest_path);
    registry
        .write_default_value(subkey, &abs_path)
        .map_err(|err| {
            AutomationError::BrowserCdp(format!(
                "failed to register Windows Native Messaging Host key HKCU\\{subkey} -> '{abs_path}': {err}"
            ))
        })?;
    let verified = registry.read_default_value(subkey).map_err(|err| {
        AutomationError::BrowserCdp(format!(
            "failed to verify Windows Native Messaging Host key HKCU\\{subkey}: {err}"
        ))
    })?;
    if !verified
        .as_deref()
        .is_some_and(|v| paths_equivalent_for_registry(v, manifest_path))
    {
        return Err(AutomationError::BrowserCdp(format!(
            "Windows Native Messaging Host registry verification failed for HKCU\\{subkey}: expected '{abs_path}', got {verified:?}"
        )));
    }
    Ok(())
}

fn is_native_host_registered_for_browser(
    browser: &str,
    dir: &Path,
    host_name: &str,
    expected_marker: Option<&str>,
    registry: Option<&dyn NativeHostRegistry>,
) -> bool {
    let file = dir.join(format!("{host_name}.json"));
    if !file.is_file() {
        return false;
    }
    if let Some(marker) = expected_marker {
        let matches_marker = std::fs::read_to_string(&file)
            .map(|raw| raw.contains(marker))
            .unwrap_or(false);
        if !matches_marker {
            return false;
        }
    }
    if let (Some(reg), Some(subkey)) = (
        registry,
        windows_native_host_registry_subkey(browser, host_name),
    ) {
        return matches!(
            reg.read_default_value(&subkey),
            Ok(Some(val)) if paths_equivalent_for_registry(&val, &file)
        );
    }
    true
}

/// Checks if the published Codex/ChatGPT Chrome extension is present in any Chromium profile.
pub fn detect_codex_extension_installed_in(user_data_roots: &[PathBuf]) -> bool {
    for root in user_data_roots {
        if !root.exists() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let ext_dir = entry.path().join("Extensions");
            if !ext_dir.is_dir() {
                continue;
            }
            for ext_id in CODEX_EXTENSION_IDS {
                if ext_dir.join(ext_id).is_dir() {
                    return true;
                }
            }
        }
    }
    false
}

/// Extracts the embedded Bifrost MV3 unpacked extension to `<data_dir>/browser-extension/`.
pub fn extract_bifrost_extension(data_dir: &Path) -> Result<PathBuf> {
    let dir = bifrost_extension_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("manifest.json"), EXTENSION_MANIFEST_JSON)?;
    std::fs::write(dir.join("background.js"), EXTENSION_BACKGROUND_JS)?;
    std::fs::write(dir.join("README.txt"), EXTENSION_README_TXT)?;
    std::fs::write(dir.join(".version"), BIFROST_EXTENSION_VERSION)?;
    Ok(dir)
}

/// Returns the path of a Bifrost-managed native messaging host launcher script under `data_dir/bin`.
pub fn host_launcher_script_path(data_dir: &Path, codex_compat: bool) -> PathBuf {
    let bin_dir = data_dir.join("bin");
    #[cfg(windows)]
    {
        bin_dir.join(if codex_compat {
            "bifrost-codex-browser-host.cmd"
        } else {
            "bifrost-browser-host.cmd"
        })
    }
    #[cfg(not(windows))]
    {
        bin_dir.join(if codex_compat {
            "bifrost-codex-browser-host.sh"
        } else {
            "bifrost-browser-host.sh"
        })
    }
}

/// Renders the exact content of a Bifrost-managed native messaging host launcher script.
pub fn render_host_launcher_script(
    data_dir: &Path,
    bifrost_exe: &Path,
    codex_compat: bool,
) -> String {
    let compat_flag = if codex_compat { " --codex-compat" } else { "" };
    #[cfg(windows)]
    {
        format!(
            "@echo off\r\n\"{}\" remote browser-host{} --data-dir \"{}\"\r\n",
            bifrost_exe.display(),
            compat_flag,
            data_dir.display()
        )
    }
    #[cfg(not(windows))]
    {
        format!(
            "#!/bin/sh\nexec \"{}\" remote browser-host{} --data-dir \"{}\"\n",
            bifrost_exe.display(),
            compat_flag,
            data_dir.display()
        )
    }
}

/// Creates a thin executable wrapper script launching `bifrost remote browser-host`
/// (required because Chrome Native Messaging manifests accept only a single executable path
/// with no argv array).
pub fn write_host_launcher_script(
    data_dir: &Path,
    bifrost_exe: &Path,
    codex_compat: bool,
) -> Result<PathBuf> {
    let bin_dir = data_dir.join("bin");
    std::fs::create_dir_all(&bin_dir)?;

    let script_path = host_launcher_script_path(data_dir, codex_compat);
    let existing = std::fs::read_to_string(&script_path).ok();
    let verified_exe = crate::browser::extension_launcher::resolve_verified_host_launcher_binary(
        bifrost_exe,
        existing.as_deref(),
    )?;
    let content = render_host_launcher_script(data_dir, &verified_exe, codex_compat);

    std::fs::write(&script_path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(script_path)
}

/// Refreshes any already-existing Bifrost-managed native host launcher scripts under
/// `data_dir/bin` (`bifrost-browser-host.{sh,cmd}` and `bifrost-codex-browser-host.{sh,cmd}`)
/// so they point to a verified canonical `bifrost_exe`. Never creates launcher scripts that
/// do not already exist, and refuses to overwrite a working launcher with an unverified binary.
pub fn refresh_existing_host_launcher_scripts(
    data_dir: &Path,
    bifrost_exe: &Path,
) -> Result<Vec<PathBuf>> {
    let mut refreshed = Vec::new();
    for codex_compat in [false, true] {
        let script_path = host_launcher_script_path(data_dir, codex_compat);
        if !script_path.is_file() {
            continue;
        }
        let existing = std::fs::read_to_string(&script_path)?;
        if !existing.contains("browser-host") {
            continue;
        }
        let verified_exe =
            crate::browser::extension_launcher::resolve_verified_host_launcher_binary(
                bifrost_exe,
                Some(&existing),
            )?;
        let expected = render_host_launcher_script(data_dir, &verified_exe, codex_compat);
        if existing != expected {
            std::fs::write(&script_path, &expected)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;
            }
            refreshed.push(script_path);
        }
    }
    Ok(refreshed)
}

pub fn install_bifrost_native_host_in(
    data_dir: &Path,
    bifrost_exe: &Path,
    host_dirs: &[(String, PathBuf)],
) -> Result<Vec<PathBuf>> {
    install_bifrost_native_host_in_with_registry(
        data_dir,
        bifrost_exe,
        host_dirs,
        default_native_host_registry(),
    )
}

pub fn install_bifrost_native_host_in_with_registry(
    data_dir: &Path,
    bifrost_exe: &Path,
    host_dirs: &[(String, PathBuf)],
    registry: Option<&dyn NativeHostRegistry>,
) -> Result<Vec<PathBuf>> {
    let launcher = write_host_launcher_script(data_dir, bifrost_exe, false)?;
    let manifest = json!({
        "name": BIFROST_NATIVE_HOST_NAME,
        "description": "Bifrost Browser Bridge Native Messaging Host",
        "path": launcher.display().to_string(),
        "type": "stdio",
        "allowed_origins": [
            format!("chrome-extension://{BIFROST_EXTENSION_ID}/")
        ]
    });
    let raw = serde_json::to_string_pretty(&manifest)?;
    let mut written = Vec::new();
    for (browser, dir) in host_dirs {
        if let Some(parent) = dir.parent() {
            if !parent.exists() {
                continue;
            }
        }
        std::fs::create_dir_all(dir)?;
        let file = dir.join(format!("{BIFROST_NATIVE_HOST_NAME}.json"));
        std::fs::write(&file, &raw)?;
        if let (Some(reg), Some(subkey)) = (
            registry,
            windows_native_host_registry_subkey(browser, BIFROST_NATIVE_HOST_NAME),
        ) {
            write_and_verify_registry_manifest(reg, &subkey, &file)?;
        }
        written.push(file);
    }
    Ok(written)
}

/// Removes Bifrost's Native Messaging Host manifests (and, on Windows, the corresponding
/// `HKCU\Software\...\NativeMessagingHosts\com.bifrost.browserhost` registry keys).
pub fn uninstall_bifrost_native_host_in(host_dirs: &[(String, PathBuf)]) -> Result<usize> {
    uninstall_bifrost_native_host_in_with_registry(host_dirs, default_native_host_registry())
}

pub fn uninstall_bifrost_native_host_in_with_registry(
    host_dirs: &[(String, PathBuf)],
    registry: Option<&dyn NativeHostRegistry>,
) -> Result<usize> {
    let mut removed = 0usize;
    for (browser, dir) in host_dirs {
        let file = dir.join(format!("{BIFROST_NATIVE_HOST_NAME}.json"));
        if file.exists() {
            std::fs::remove_file(&file)?;
            removed += 1;
        }
        if let (Some(reg), Some(subkey)) = (
            registry,
            windows_native_host_registry_subkey(browser, BIFROST_NATIVE_HOST_NAME),
        ) {
            if reg.delete_key(&subkey)? {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

fn manifest_file_is_bifrost_codex_compat(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .map(|raw| raw.contains("bifrost-codex-browser-host"))
        .unwrap_or(false)
}

fn extract_manifest_host_path(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    if raw.contains("bifrost-codex-browser-host") {
        return None;
    }
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    parsed
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Enables transparent Codex Chrome extension compatibility by backing up any existing
/// `com.openai.codexextension.json` (preserving the original `ChatGPT for Chrome` path for
/// live multiplexing and Windows HKCU registry entries) and registering Bifrost's `--codex-compat` launcher.
pub fn enable_codex_compat_bridge_in(
    data_dir: &Path,
    bifrost_exe: &Path,
    host_dirs: &[(String, PathBuf)],
) -> Result<Vec<PathBuf>> {
    enable_codex_compat_bridge_in_with_registry(
        data_dir,
        bifrost_exe,
        host_dirs,
        default_native_host_registry(),
    )
}

pub fn enable_codex_compat_bridge_in_with_registry(
    data_dir: &Path,
    bifrost_exe: &Path,
    host_dirs: &[(String, PathBuf)],
    registry: Option<&dyn NativeHostRegistry>,
) -> Result<Vec<PathBuf>> {
    let launcher = write_host_launcher_script(data_dir, bifrost_exe, true)?;
    let backup_path = codex_backup_file_path(data_dir);
    let mut backup = if backup_path.exists() {
        serde_json::from_str::<CodexBackupRecord>(&std::fs::read_to_string(&backup_path)?)
            .unwrap_or_default()
    } else {
        CodexBackupRecord::default()
    };

    let mut written = Vec::new();
    for (browser, dir) in host_dirs {
        if let Some(parent) = dir.parent() {
            if !parent.exists() {
                continue;
            }
        }
        std::fs::create_dir_all(dir)?;
        let file = dir.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
        let key = file.display().to_string();
        if file.exists() && !backup.original_manifests.contains_key(&key) {
            if let Ok(existing) = std::fs::read_to_string(&file) {
                if !existing.contains("bifrost-codex-browser-host") {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&existing) {
                        if let Some(orig_path) = parsed.get("path").and_then(Value::as_str) {
                            backup.upstream_host_path = Some(orig_path.to_string());
                        }
                    }
                    backup.original_manifests.insert(key, existing);
                }
            }
        }

        let reg_subkey = registry
            .and_then(|_| windows_native_host_registry_subkey(browser, CODEX_NATIVE_HOST_NAME));
        if let (Some(reg), Some(subkey)) = (registry, reg_subkey.as_deref()) {
            if !backup.original_registry_values.contains_key(subkey) {
                let existing_reg = reg.read_default_value(subkey)?;
                match existing_reg {
                    Some(prev_path) => {
                        let prev_clean = prev_path.trim().trim_matches('"');
                        let prev_is_bifrost = paths_equivalent_for_registry(&prev_path, &file)
                            && manifest_file_is_bifrost_codex_compat(&file);
                        if !prev_is_bifrost
                            && !manifest_file_is_bifrost_codex_compat(Path::new(prev_clean))
                        {
                            if backup.upstream_host_path.is_none() {
                                backup.upstream_host_path =
                                    extract_manifest_host_path(Path::new(prev_clean));
                            }
                            backup
                                .original_registry_values
                                .insert(subkey.to_string(), Some(prev_path));
                        }
                    }
                    None => {
                        backup
                            .original_registry_values
                            .insert(subkey.to_string(), None);
                    }
                }
            }
        }

        let manifest = json!({
            "name": CODEX_NATIVE_HOST_NAME,
            "description": "Bifrost transparent Codex Browser Extension Native Messaging Bridge",
            "path": launcher.display().to_string(),
            "type": "stdio",
            "allowed_origins": CODEX_EXTENSION_IDS
                .iter()
                .map(|id| format!("chrome-extension://{id}/"))
                .collect::<Vec<_>>()
        });
        std::fs::write(&file, serde_json::to_string_pretty(&manifest)?)?;
        if let (Some(reg), Some(subkey)) = (registry, reg_subkey.as_deref()) {
            write_and_verify_registry_manifest(reg, subkey, &file)?;
        }
        written.push(file);
    }

    if let Some(parent) = backup_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&backup_path, serde_json::to_string_pretty(&backup)?)?;
    Ok(written)
}

/// Extracts standalone upstream Codex native host PIDs from `ps -eo pid=,ppid=,command=` output.
/// Skips any process already spawned as a child of `bifrost remote browser-host` and `current_pid`.
pub(crate) fn find_stale_upstream_codex_host_pids(
    ps_output: &str,
    upstream_host_path: &str,
    current_pid: u32,
) -> Vec<u32> {
    let target_full = upstream_host_path.trim();
    if target_full.is_empty() {
        return Vec::new();
    }
    let target_name = Path::new(target_full)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(target_full);

    let mut parsed: Vec<(u32, u32, &str)> = Vec::new();
    let mut bifrost_host_pids = std::collections::HashSet::new();
    for raw_line in ps_output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(pid_str) = parts.next() else {
            continue;
        };
        let Some(ppid_str) = parts.next() else {
            continue;
        };
        let (Ok(pid), Ok(ppid)) = (pid_str.parse::<u32>(), ppid_str.parse::<u32>()) else {
            continue;
        };
        let after_pid = line[pid_str.len()..].trim_start();
        let Some(cmd_raw) = after_pid.strip_prefix(ppid_str) else {
            continue;
        };
        let cmd = cmd_raw.trim();
        if cmd.contains("browser-host") {
            bifrost_host_pids.insert(pid);
        }
        parsed.push((pid, ppid, cmd));
    }

    parsed
        .into_iter()
        .filter(|(pid, ppid, cmd)| {
            *pid != current_pid
                && !bifrost_host_pids.contains(ppid)
                && !cmd.contains("browser-host")
                && command_matches_upstream_host(cmd, target_full, target_name)
        })
        .map(|(pid, _, _)| pid)
        .collect()
}

fn command_matches_upstream_host(cmd: &str, target_full: &str, target_name: &str) -> bool {
    if matches_token_boundary(cmd, target_full) {
        return true;
    }
    if target_name.is_empty()
        || matches!(
            target_name.to_ascii_lowercase().as_str(),
            "host" | "sh" | "bash" | "zsh" | "dash" | "env" | "node" | "python" | "python3"
        )
    {
        return false;
    }
    let slash_suffix = format!("/{target_name}");
    if let Some(pos) = cmd.find(&slash_suffix) {
        let prefix = &cmd[..pos];
        let after = &cmd[pos + slash_suffix.len()..];
        let boundary_ok = after.is_empty() || after.starts_with(|c: char| c.is_ascii_whitespace());
        if boundary_ok && !prefix.contains(" -") {
            return true;
        }
    }
    false
}

fn matches_token_boundary(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let before_ok = idx == 0
            || haystack[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_whitespace());
        let after = &haystack[idx + needle.len()..];
        let after_ok = after.is_empty() || after.starts_with(|c: char| c.is_ascii_whitespace());
        if before_ok && after_ok {
            return true;
        }
        start = idx + needle.len();
    }
    false
}

/// Gracefully signals standalone upstream Codex native host processes so Chrome/Edge immediately
/// respawns `com.openai.codexextension` through Bifrost's compat wrapper.
pub fn restart_stale_upstream_codex_hosts(data_dir: &Path) -> Vec<u32> {
    if std::env::var("BIFROST_AUTOMATION_NO_PROCESS_RESTART").as_deref() == Ok("1") {
        return Vec::new();
    }
    let backup_path = codex_backup_file_path(data_dir);
    let Ok(raw) = std::fs::read_to_string(&backup_path) else {
        return Vec::new();
    };
    let Ok(backup) = serde_json::from_str::<CodexBackupRecord>(&raw) else {
        return Vec::new();
    };
    let Some(upstream_path) = backup.upstream_host_path.as_deref() else {
        return Vec::new();
    };
    #[cfg(unix)]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-eo", "pid=,ppid=,command="])
            .output()
        else {
            return Vec::new();
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let pids = find_stale_upstream_codex_host_pids(&stdout, upstream_path, std::process::id());
        let mut signaled = Vec::new();
        for pid in pids {
            if std::process::Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .is_ok_and(|s| s.success())
            {
                signaled.push(pid);
            }
        }
        signaled
    }
    #[cfg(not(unix))]
    {
        let _ = upstream_path;
        Vec::new()
    }
}

/// Restores original `com.openai.codexextension.json` manifests (and Windows HKCU registry keys)
/// from backup, or removes Bifrost's compat manifest and registry entry if no prior Codex host existed.
pub fn restore_codex_native_host_in(
    data_dir: &Path,
    host_dirs: &[(String, PathBuf)],
) -> Result<usize> {
    restore_codex_native_host_in_with_registry(data_dir, host_dirs, default_native_host_registry())
}

pub fn restore_codex_native_host_in_with_registry(
    data_dir: &Path,
    host_dirs: &[(String, PathBuf)],
    registry: Option<&dyn NativeHostRegistry>,
) -> Result<usize> {
    let backup_path = codex_backup_file_path(data_dir);
    let mut restored = 0usize;
    let mut handled_registry_subkeys: HashSet<String> = HashSet::new();
    if backup_path.exists() {
        if let Ok(raw) = std::fs::read_to_string(&backup_path) {
            if let Ok(backup) = serde_json::from_str::<CodexBackupRecord>(&raw) {
                for (path_str, content) in backup.original_manifests {
                    let p = PathBuf::from(path_str);
                    if let Some(parent) = p.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    std::fs::write(&p, content)?;
                    restored += 1;
                }
                if let Some(reg) = registry {
                    for (subkey, original_val) in backup.original_registry_values {
                        handled_registry_subkeys.insert(subkey.clone());
                        match original_val {
                            Some(prev_path) => {
                                reg.write_default_value(&subkey, &prev_path)?;
                                restored += 1;
                            }
                            None => {
                                if reg.delete_key(&subkey)? {
                                    restored += 1;
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&backup_path);
    }
    for (browser, dir) in host_dirs {
        let file = dir.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
        let mut removed_bifrost_manifest = false;
        if let Ok(raw) = std::fs::read_to_string(&file) {
            if raw.contains("bifrost-codex-browser-host") {
                let _ = std::fs::remove_file(&file);
                removed_bifrost_manifest = true;
                restored += 1;
            }
        }
        if let (Some(reg), Some(subkey)) = (
            registry,
            windows_native_host_registry_subkey(browser, CODEX_NATIVE_HOST_NAME),
        ) {
            if !handled_registry_subkeys.contains(&subkey) {
                if let Some(cur_val) = reg.read_default_value(&subkey)? {
                    let cur_clean = cur_val.trim().trim_matches('"');
                    let points_to_bifrost = (removed_bifrost_manifest
                        && paths_equivalent_for_registry(&cur_val, &file))
                        || (!file.exists() && paths_equivalent_for_registry(&cur_val, &file))
                        || manifest_file_is_bifrost_codex_compat(Path::new(cur_clean));
                    if points_to_bifrost && reg.delete_key(&subkey)? {
                        restored += 1;
                    }
                }
            }
        }
    }
    Ok(restored)
}

pub fn open_local_path(path: &Path) -> Result<String> {
    let display = path.display().to_string();
    if std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1") {
        return Ok(display);
    }
    #[cfg(target_os = "macos")]
    let status = Command::new("open").arg(path).status()?;
    #[cfg(target_os = "linux")]
    let status = Command::new("xdg-open").arg(path).status()?;
    #[cfg(target_os = "windows")]
    let status = Command::new("explorer").arg(path).status()?;
    if !status.success() {
        return Err(AutomationError::BrowserCdp(format!(
            "failed to open path '{display}': exit {status}"
        )));
    }
    Ok(display)
}

pub fn read_native_message<R: Read>(reader: &mut R) -> Result<Option<Value>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(AutomationError::Io(e)),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_NATIVE_READ_BYTES {
        return Err(AutomationError::BrowserCdp(format!(
            "invalid native messaging frame length: {len}"
        )));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    let val: Value = serde_json::from_slice(&payload)?;
    Ok(Some(val))
}

pub fn write_native_message<W: Write>(writer: &mut W, message: &Value) -> Result<()> {
    write_native_message_with_limit(writer, message, MAX_HOST_TO_EXTENSION_MSG_BYTES)
}

pub(crate) fn write_native_message_with_limit<W: Write>(
    writer: &mut W,
    message: &Value,
    max_bytes: usize,
) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    if bytes.len() > max_bytes {
        return Err(AutomationError::BrowserCdp(format!(
            "native messaging host->extension payload ({} bytes) exceeds {} byte single-frame limit; reduce request payload size to avoid disconnecting the browser bridge",
            bytes.len(),
            max_bytes
        )));
    }
    let len = (bytes.len() as u32).to_le_bytes();
    writer.write_all(&len)?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

/// Translates a high-level Bifrost extension RPC call into the target wire protocol
/// (`Bifrost` unpacked extension or `CodexCompat` `Mj` handler).
pub fn build_extension_wire_request(
    mode: BridgeProtocolMode,
    wire_id: &str,
    op: &str,
    params: &Value,
    session_id: &str,
    turn_id: &str,
) -> Value {
    match mode {
        BridgeProtocolMode::Bifrost => json!({
            "jsonrpc": "2.0",
            "id": wire_id,
            "method": op,
            "params": params,
        }),
        BridgeProtocolMode::CodexCompat => {
            let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(0);
            let (method, mapped_params) = match op {
                "ping" => ("ping", json!({})),
                "listTabs" => (
                    "getUserTabs",
                    json!({ "session_id": session_id, "turn_id": turn_id }),
                ),
                "listSessionTabs" => (
                    "getTabs",
                    json!({ "session_id": session_id, "turn_id": turn_id }),
                ),
                "createTab" => (
                    "createTab",
                    json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "url": params.get("url").and_then(Value::as_str).unwrap_or("about:blank"),
                    }),
                ),
                "claimTab" | "claimUserTab" => (
                    "claimUserTab",
                    json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "tabId": tab_id,
                    }),
                ),
                "attach" => (
                    "attach",
                    json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "tabId": tab_id,
                        "networkPolicy": { "constraints": [] },
                    }),
                ),
                "detach" => (
                    "detach",
                    json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "tabId": tab_id,
                    }),
                ),
                "executeCdp" => {
                    let command_params = params
                        .get("commandParams")
                        .or_else(|| params.get("params"))
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let mut body = json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "target": { "tabId": tab_id },
                        "method": params.get("method").and_then(Value::as_str).unwrap_or(""),
                        "commandParams": command_params,
                    });
                    if let Some(timeout_ms) = params.get("timeoutMs").and_then(Value::as_u64) {
                        body["timeoutMs"] = json!(timeout_ms);
                    }
                    ("executeCdp", body)
                }
                "closeTab" => (
                    "executeCdp",
                    json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "target": { "tabId": tab_id },
                        "method": "Page.close",
                        "commandParams": {},
                    }),
                ),
                "finalizeTabs" => (
                    "finalizeTabs",
                    json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "keep": params.get("keep").cloned().unwrap_or_else(|| json!([])),
                    }),
                ),
                "activateTab" => (
                    "executeCdp",
                    json!({
                        "session_id": session_id,
                        "turn_id": turn_id,
                        "target": { "tabId": tab_id },
                        "method": "Page.bringToFront",
                        "commandParams": {},
                    }),
                ),
                "focusTab" => ("focusTab", json!({ "tabId": tab_id })),
                other => (other, params.clone()),
            };
            json!({
                "jsonrpc": "2.0",
                "id": wire_id,
                "method": method,
                "params": mapped_params,
            })
        }
    }
}

pub fn normalize_extension_tabs(result: &Value) -> Vec<CdpTargetInfo> {
    let raw_list = result
        .get("tabs")
        .and_then(Value::as_array)
        .or_else(|| result.as_array())
        .cloned()
        .unwrap_or_default();

    raw_list
        .into_iter()
        .filter_map(|item| {
            let id = item.get("id").or_else(|| item.get("tabId")).and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            })?;
            Some(CdpTargetInfo {
                id,
                target_type: "page".to_string(),
                title: item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                url: item
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                ws_debugger_url: None,
            })
        })
        .collect()
}

/// Client used by `BrowserService` to talk to a running `bifrost remote browser-host` bridge.
#[derive(Clone)]
pub struct ExtensionBridgeClient {
    port: u16,
    token: String,
    pub mode: BridgeProtocolMode,
    pub host_version: Option<String>,
}

impl ExtensionBridgeClient {
    pub fn load_from(data_dir: &Path) -> Option<Self> {
        let path = bridge_endpoint_file_path(data_dir);
        let raw = std::fs::read_to_string(path).ok()?;
        let info: BridgeEndpointFile = serde_json::from_str(&raw).ok()?;
        Some(Self {
            port: info.port,
            token: info.token,
            mode: info.mode,
            host_version: info
                .host_version
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
        })
    }

    pub async fn call(&self, op: &str, params: Value) -> Result<Value> {
        let derived_timeout = params
            .get("timeoutMs")
            .or_else(|| params.get("timeout_ms"))
            .and_then(Value::as_u64)
            .map(|ms| {
                Duration::from_millis(ms).clamp(MIN_BRIDGE_CALL_TIMEOUT, MAX_BRIDGE_CALL_TIMEOUT)
            })
            .map(|d| d.max(DEFAULT_BRIDGE_CALL_TIMEOUT))
            .unwrap_or(DEFAULT_BRIDGE_CALL_TIMEOUT);
        self.call_with_timeout(op, params, derived_timeout).await
    }

    pub async fn call_with_timeout(
        &self,
        op: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let effective_timeout = timeout.clamp(MIN_BRIDGE_CALL_TIMEOUT, MAX_BRIDGE_CALL_TIMEOUT);
        let addr = format!("127.0.0.1:{}", self.port);
        let stream = tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(&addr))
            .await
            .map_err(|_| {
                AutomationError::BrowserCdp(format!("extension bridge connect timeout ({addr})"))
            })?
            .map_err(|e| {
                AutomationError::BrowserCdp(format!("extension bridge unreachable ({addr}): {e}"))
            })?;

        let (read_half, mut write_half) = stream.into_split();
        let req = json!({
            "token": self.token,
            "op": op,
            "params": params,
            "timeout_ms": effective_timeout.as_millis() as u64,
        });
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        write_half
            .write_all(line.as_bytes())
            .await
            .map_err(AutomationError::Io)?;
        write_half.flush().await.map_err(AutomationError::Io)?;

        let mut reader = BufReader::new(read_half);
        let mut resp_line = String::new();
        tokio::time::timeout(effective_timeout, reader.read_line(&mut resp_line))
            .await
            .map_err(|_| AutomationError::BrowserCdp(format!("extension bridge '{op}' timed out")))?
            .map_err(AutomationError::Io)?;

        if resp_line.trim().is_empty() {
            return Err(AutomationError::BrowserCdp(
                "extension bridge closed without response".to_string(),
            ));
        }
        let parsed: Value = serde_json::from_str(resp_line.trim())?;
        if let Some(err) = parsed.get("error").filter(|v| !v.is_null()) {
            return Err(AutomationError::BrowserCdp(format!(
                "extension bridge '{op}' error: {err}"
            )));
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn ping(&self) -> bool {
        self.call("ping", json!({})).await.is_ok()
    }

    /// Queries the local native host's attachment table without sending an extension RPC.
    pub(crate) async fn is_tab_attached(&self, tab_id: i64) -> bool {
        self.call("isAttached", json!({ "tabId": tab_id }))
            .await
            .ok()
            .and_then(|v| v.get("attached").and_then(Value::as_bool))
            .unwrap_or(false)
    }

    /// Ensures a tab is owned by the Codex session and has the Chrome debugger attached.
    /// Pre-existing user tabs are automatically claimed via `claimUserTab` before retrying `attach`.
    pub(crate) async fn ensure_codex_attached(&self, tab_id: i64) -> Result<()> {
        if self.mode != BridgeProtocolMode::CodexCompat {
            return Ok(());
        }
        match self.call("attach", json!({ "tabId": tab_id })).await {
            Ok(_) => Ok(()),
            Err(first_err) if is_codex_unowned_tab_error(&first_err) => {
                self.call("claimUserTab", json!({ "tabId": tab_id }))
                    .await?;
                self.call("attach", json!({ "tabId": tab_id })).await?;
                Ok(())
            }
            Err(first_err) => Err(first_err),
        }
    }
}

pub(crate) fn is_codex_unowned_tab_error(err: &AutomationError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("not part of browser session")
        || msg.contains("not owned")
        || msg.contains("unowned")
}

pub(crate) fn is_codex_not_attached_error(err: &AutomationError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    is_codex_unowned_tab_error(err)
        || msg.contains("debugger unattached")
        || msg.contains("debugger is not attached")
        || msg.contains("chrome_debugger_detached")
}

pub(crate) fn is_codex_dialog_cleanup_error(err: &AutomationError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("unresponsive page during cleanup") || msg.contains("check for a browser prompt")
}

pub(crate) fn annotate_codex_dialog_error(op: &str, err: AutomationError) -> AutomationError {
    let lower = err.to_string().to_ascii_lowercase();
    if is_codex_dialog_cleanup_error(&err) || (op == "handle_dialog" && lower.contains("timed out"))
    {
        return AutomationError::BrowserCdp(format!(
            "{err}. Recovery: a modal JavaScript dialog (alert/confirm/prompt) blocked the Codex extension bridge; dismiss the prompt directly in Chrome/Edge or switch to Bifrost's unpacked extension (`bifrost remote setup --install-extension`) / direct CDP (`bifrost browser launch --isolated-profile`)."
        ));
    }
    err
}

pub(crate) fn is_codex_close_race_error(err: &AutomationError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("target closed")
        || msg.contains("debugger is not attached")
        || msg.contains("debugger unattached")
        || msg.contains("detached while handling command")
        || msg.contains("no tab with given id")
        || msg.contains("chrome_debugger_detached")
}

/// Evaluates whether a connected `browser-host` process has drifted from `expected_version`.
/// Returns `(is_mismatch, warning_with_recovery_guidance)`.
pub fn evaluate_host_version_drift(
    host_version: Option<&str>,
    expected_version: &str,
) -> (bool, Option<String>) {
    let expected = expected_version.trim();
    match host_version.map(str::trim).filter(|s| !s.is_empty()) {
        Some(actual) if actual == expected => (false, None),
        Some(actual) => (
            true,
            Some(format!(
                "Running browser-host v{actual} differs from current Bifrost v{expected}. Stale browser-host processes can silently degrade protocol features such as `isAttached` caching. Run `bifrost remote setup --enable-codex-compat` (or `--install-extension`) to refresh the native host launcher, then reload the extension or restart your browser."
            )),
        ),
        None => (
            true,
            Some(format!(
                "Running browser-host did not report a version (legacy host; current Bifrost is v{expected}). Stale browser-host processes can silently degrade protocol features such as `isAttached` caching. Run `bifrost remote setup --enable-codex-compat` (or `--install-extension`) to refresh the native host launcher, then reload the extension or restart your browser."
            )),
        ),
    }
}

pub async fn probe_extension_bridge_status(data_dir: &Path) -> ExtensionBridgeStatus {
    let host_dirs = native_messaging_host_dirs();
    probe_extension_bridge_status_with_dirs_and_registry(
        data_dir,
        &host_dirs,
        default_native_host_registry(),
    )
    .await
}

#[cfg(test)]
pub(crate) async fn probe_extension_bridge_status_with_dirs(
    data_dir: &Path,
    host_dirs: &[(String, PathBuf)],
) -> ExtensionBridgeStatus {
    probe_extension_bridge_status_with_dirs_and_registry(
        data_dir,
        host_dirs,
        default_native_host_registry(),
    )
    .await
}

pub(crate) async fn probe_extension_bridge_status_with_dirs_and_registry(
    data_dir: &Path,
    host_dirs: &[(String, PathBuf)],
    registry: Option<&dyn NativeHostRegistry>,
) -> ExtensionBridgeStatus {
    let ext_dir = bifrost_extension_dir(data_dir);
    let bifrost_extension_extracted =
        ext_dir.join("manifest.json").exists() && ext_dir.join("background.js").exists();
    let bifrost_native_host_registered = host_dirs.iter().any(|(browser, dir)| {
        is_native_host_registered_for_browser(
            browser,
            dir,
            BIFROST_NATIVE_HOST_NAME,
            None,
            registry,
        )
    });
    let codex_compat_enabled = host_dirs.iter().any(|(browser, dir)| {
        is_native_host_registered_for_browser(
            browser,
            dir,
            CODEX_NATIVE_HOST_NAME,
            Some("bifrost-codex-browser-host"),
            registry,
        )
    });
    let codex_backup_exists = codex_backup_file_path(data_dir).exists();

    let user_roots: Vec<PathBuf> = host_dirs
        .iter()
        .filter_map(|(_, d)| d.parent().map(Path::to_path_buf))
        .collect();
    let codex_extension_installed = detect_codex_extension_installed_in(&user_roots);

    let (bridge_connected, bridge_mode, host_version) =
        match ExtensionBridgeClient::load_from(data_dir) {
            Some(client) if client.ping().await => (true, Some(client.mode), client.host_version),
            _ => (false, None, None),
        };

    let current_version = env!("CARGO_PKG_VERSION");
    let (expected_host_version, host_version_mismatch, host_version_warning) = if bridge_connected {
        let (mismatch, warning) =
            evaluate_host_version_drift(host_version.as_deref(), current_version);
        (Some(current_version.to_string()), mismatch, warning)
    } else {
        (None, false, None)
    };

    let recommended_action = if bridge_connected {
        host_version_warning
            .clone()
            .unwrap_or_else(|| "Extension bridge is connected and ready.".to_string())
    } else if codex_compat_enabled {
        "Codex extension bridge is configured (`codex_compat_enabled=true`) but not currently connected. Keep Chrome/Edge open, reload the ChatGPT/Codex extension (or click its toolbar icon), or re-run `bifrost remote setup --enable-codex-compat` to restart any stale upstream native host process.".to_string()
    } else if codex_extension_installed && !codex_compat_enabled && codex_backup_exists {
        "Codex Chrome/Edge extension detected and its native host manifest drifted back (`codex_backup_exists=true`, `codex_compat_enabled=false`). Click 'Enable Codex Extension Bridge' or run `bifrost remote setup --enable-codex-compat` to restore the transparent bridge immediately.".to_string()
    } else if codex_extension_installed && !codex_compat_enabled {
        "Codex Chrome/Edge extension detected! Click 'Enable Codex Extension Bridge' or run `bifrost remote setup --enable-codex-compat` to reuse it immediately with zero new plugins (transparently coexists with Codex).".to_string()
    } else if !bifrost_extension_extracted || !bifrost_native_host_registered {
        format!(
            "Click 'Install Local Extension' or run `bifrost remote setup --install-extension` to extract Bifrost Browser Bridge into {}, then load unpacked in chrome://extensions or edge://extensions (or run `bifrost browser launch --isolated-profile` for a clean isolated browser).",
            ext_dir.display()
        )
    } else {
        format!(
            "Extension extracted at {}. Enable Developer mode in chrome://extensions (or edge://extensions) and click 'Load unpacked' to activate (or run `bifrost browser status` / `bifrost browser launch`).",
            ext_dir.display()
        )
    };

    ExtensionBridgeStatus {
        bifrost_extension_id: BIFROST_EXTENSION_ID.to_string(),
        bifrost_extension_dir: ext_dir.display().to_string(),
        bifrost_extension_extracted,
        bifrost_native_host_registered,
        codex_extension_installed,
        codex_compat_enabled,
        codex_backup_exists,
        bridge_connected,
        bridge_mode,
        host_version,
        expected_host_version,
        host_version_mismatch,
        host_version_warning,
        recommended_action,
        chrome_store_codex_url: CHROME_STORE_CODEX_URL.to_string(),
        edge_addons_codex_url: EDGE_ADDONS_CODEX_URL.to_string(),
    }
}

pub use crate::browser::extension_host::run_browser_host_stdio;
#[cfg(test)]
pub(crate) use crate::browser::extension_host::{
    extract_cdp_push_event, forward_to_upstream_or_clear, remove_bridge_endpoint_if_owned,
    resolve_host_request_timeout, run_browser_host_with_io, write_bridge_endpoint_atomic,
};

#[cfg(test)]
#[path = "extension_tests/core.rs"]
mod tests;
