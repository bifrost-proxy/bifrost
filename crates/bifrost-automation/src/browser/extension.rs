use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use crate::browser::cdp::is_extension_session_broken_error_msg;
use crate::browser::discovery::CdpTargetInfo;
use crate::config::{AutomationError, Result};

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

const MAX_NATIVE_MSG_BYTES: usize = 16 * 1024 * 1024;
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

    #[cfg(windows)]
    let script_path = bin_dir.join(if codex_compat {
        "bifrost-codex-browser-host.cmd"
    } else {
        "bifrost-browser-host.cmd"
    });
    #[cfg(not(windows))]
    let script_path = bin_dir.join(if codex_compat {
        "bifrost-codex-browser-host.sh"
    } else {
        "bifrost-browser-host.sh"
    });

    let compat_flag = if codex_compat { " --codex-compat" } else { "" };
    #[cfg(windows)]
    let content = format!(
        "@echo off\r\n\"{}\" remote browser-host{} --data-dir \"{}\"\r\n",
        bifrost_exe.display(),
        compat_flag,
        data_dir.display()
    );
    #[cfg(not(windows))]
    let content = format!(
        "#!/bin/sh\nexec \"{}\" remote browser-host{} --data-dir \"{}\"\n",
        bifrost_exe.display(),
        compat_flag,
        data_dir.display()
    );

    std::fs::write(&script_path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(script_path)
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
    if len == 0 || len > MAX_NATIVE_MSG_BYTES {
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
    let bytes = serde_json::to_vec(message)?;
    if bytes.len() > MAX_NATIVE_MSG_BYTES {
        return Err(AutomationError::BrowserCdp(format!(
            "native messaging payload too large ({} bytes)",
            bytes.len()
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
        })
    }

    pub async fn call(&self, op: &str, params: Value) -> Result<Value> {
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
        tokio::time::timeout(Duration::from_secs(15), reader.read_line(&mut resp_line))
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
            "{err}. Recovery: a modal JavaScript dialog (alert/confirm/prompt) blocked the Codex extension bridge; dismiss the prompt directly in Chrome/Edge or switch to Bifrost's unpacked extension (`bifrost remote setup --install-extension`) / direct CDP (`bifrost browser launch`)."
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

    let (bridge_connected, bridge_mode) = match ExtensionBridgeClient::load_from(data_dir) {
        Some(client) if client.ping().await => (true, Some(client.mode)),
        _ => (false, None),
    };

    let recommended_action = if bridge_connected {
        "Extension bridge is connected and ready.".to_string()
    } else if codex_extension_installed && !codex_compat_enabled {
        "Codex Chrome/Edge extension detected! Click 'Enable Codex Extension Bridge' or run `bifrost remote setup --enable-codex-compat` to reuse it immediately with zero new plugins (transparently coexists with Codex).".to_string()
    } else if !bifrost_extension_extracted || !bifrost_native_host_registered {
        format!(
            "Click 'Install Local Extension' or run `bifrost remote setup --install-extension` to extract Bifrost Browser Bridge into {}, then load unpacked in chrome://extensions or edge://extensions (or run `bifrost browser launch` for a managed browser).",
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
        recommended_action,
        chrome_store_codex_url: CHROME_STORE_CODEX_URL.to_string(),
        edge_addons_codex_url: EDGE_ADDONS_CODEX_URL.to_string(),
    }
}

/// Runs the Chrome Native Messaging stdio host process (`bifrost remote browser-host`).
/// Exposes an authenticated loopback TCP bridge in `<data_dir>/run/browser-host.json`
/// and (in `CodexCompat` mode) transparently multiplexes with an upstream `ChatGPT for Chrome`
/// binary if one was backed up, so Codex itself keeps working seamlessly.
pub async fn run_browser_host_stdio(data_dir: &Path, mode: BridgeProtocolMode) -> Result<()> {
    run_browser_host_with_io(
        data_dir,
        mode,
        io::stdin(),
        io::stdout(),
        Duration::from_secs(14),
    )
    .await
}

pub(crate) fn extract_cdp_push_event(msg: &Value) -> Option<(i64, Value)> {
    if msg.get("id").is_some() {
        return None;
    }
    let parse_tab_id = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
    };
    if msg.get("method").and_then(Value::as_str) == Some("onCDPEvent") {
        let inner = msg.get("params")?;
        let tab_id = inner
            .pointer("/source/tabId")
            .or_else(|| inner.get("tabId"))
            .and_then(parse_tab_id)?;
        let cdp_method = inner.get("method").and_then(Value::as_str)?;
        let cdp_params = inner.get("params").cloned().unwrap_or_else(|| json!({}));
        return Some((
            tab_id,
            json!({ "method": cdp_method, "params": cdp_params }),
        ));
    }
    let is_cdp_event = msg.get("event").and_then(Value::as_str) == Some("cdpEvent");
    let method = msg.get("method").and_then(Value::as_str)?;
    let tab_id = msg
        .get("tabId")
        .or_else(|| {
            (!is_cdp_event)
                .then(|| msg.pointer("/params/tabId"))
                .flatten()
        })
        .and_then(parse_tab_id)?;
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    Some((tab_id, json!({ "method": method, "params": params })))
}

fn push_host_tab_event(buffers: &Mutex<HashMap<i64, VecDeque<Value>>>, tab_id: i64, event: Value) {
    let mut guard = buffers.lock();
    let queue = guard.entry(tab_id).or_default();
    if queue.len() >= MAX_HOST_TAB_EVENTS {
        queue.pop_front();
    }
    queue.push_back(event);
}

pub(crate) async fn run_browser_host_with_io<R, W>(
    data_dir: &Path,
    mode: BridgeProtocolMode,
    mut stdin: R,
    stdout: W,
    request_timeout: Duration,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = uuid::Uuid::new_v4().to_string();
    let session_id = load_or_create_host_session_id(data_dir);
    let turn_id = Arc::new(Mutex::new(uuid::Uuid::new_v4().to_string()));

    let ep_path = bridge_endpoint_file_path(data_dir);
    if let Some(parent) = ep_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let ep_info = BridgeEndpointFile {
        port,
        token: token.clone(),
        mode,
        pid: std::process::id(),
    };
    std::fs::write(&ep_path, serde_json::to_string_pretty(&ep_info)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&ep_path, std::fs::Permissions::from_mode(0o600));
    }

    let pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let event_buffers: Arc<Mutex<HashMap<i64, VecDeque<Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let attached_tabs: Arc<Mutex<HashSet<i64>>> = Arc::new(Mutex::new(HashSet::new()));
    let stdout_lock: Arc<Mutex<W>> = Arc::new(Mutex::new(stdout));
    let next_req_id = Arc::new(AtomicU64::new(1));

    // In CodexCompat mode, optionally spawn the backed-up original upstream host for transparent multiplexing.
    let mut upstream_child: Option<Child> = None;
    let upstream_stdin: Arc<Mutex<Option<std::process::ChildStdin>>> = Arc::new(Mutex::new(None));
    if mode == BridgeProtocolMode::CodexCompat {
        let backup_path = codex_backup_file_path(data_dir);
        if let Ok(raw) = std::fs::read_to_string(&backup_path) {
            if let Ok(backup) = serde_json::from_str::<CodexBackupRecord>(&raw) {
                if let Some(orig) = backup.upstream_host_path.filter(|p| Path::new(p).exists()) {
                    match Command::new(&orig)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(mut child) => {
                            let child_in = child.stdin.take();
                            let child_out = child.stdout.take();
                            *upstream_stdin.lock() = child_in;
                            if let Some(mut reader) = child_out {
                                let stdout_fwd = stdout_lock.clone();
                                std::thread::spawn(move || {
                                    while let Ok(Some(msg)) = read_native_message(&mut reader) {
                                        let mut out = stdout_fwd.lock();
                                        if write_native_message(&mut *out, &msg).is_err() {
                                            break;
                                        }
                                    }
                                });
                            }
                            upstream_child = Some(child);
                            info!(
                                "codex-compat transparent multiplexing active with upstream host"
                            );
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to spawn upstream codex native host; continuing standalone");
                        }
                    }
                }
            }
        }
    }

    // Background thread reading Chrome/Edge Native Messaging frames from stdin.
    let pending_reader = pending.clone();
    let event_buffers_reader = event_buffers.clone();
    let upstream_in_reader = upstream_stdin.clone();
    let stdout_reader = stdout_lock.clone();
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    std::thread::spawn(move || {
        while let Ok(Some(msg)) = read_native_message(&mut stdin) {
            let id_str = msg.get("id").and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            });
            if let Some(id) = id_str {
                if let Some(tx) = pending_reader.lock().remove(&id) {
                    let _ = tx.send(msg);
                    continue;
                }
            }
            if let Some((tab_id, ev)) = extract_cdp_push_event(&msg) {
                push_host_tab_event(&event_buffers_reader, tab_id, ev);
                if msg.get("event").and_then(Value::as_str) == Some("cdpEvent") {
                    continue;
                }
            }
            // In standalone CodexCompat mode (no upstream Codex host), answer the extension's
            // 30s heartbeat ping directly so the extension does not auto-detach all debuggers.
            if mode == BridgeProtocolMode::CodexCompat
                && msg.get("method").and_then(Value::as_str) == Some("ping")
                && msg.get("id").is_some()
                && upstream_in_reader.lock().is_none()
            {
                let pong = json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": "pong",
                });
                let mut out = stdout_reader.lock();
                let _ = write_native_message(&mut *out, &pong);
                continue;
            }
            // Not a Bifrost-originated response -> forward transparently to upstream Codex host if running.
            if let Some(ref mut up_in) = *upstream_in_reader.lock() {
                let _ = write_native_message(up_in, &msg);
            }
        }
        let _ = shutdown_tx.send(());
    });

    info!(
        port,
        ?mode,
        "bifrost browser native messaging host listening"
    );

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                debug!("browser native host stdin closed; shutting down");
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue; };
                let expected_token = token.clone();
                let pending_c = pending.clone();
                let events_c = event_buffers.clone();
                let attached_c = attached_tabs.clone();
                let stdout_c = stdout_lock.clone();
                let seq_c = next_req_id.clone();
                let sid = session_id.clone();
                let turn_id_c = turn_id.clone();
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let req: Value = match serde_json::from_str(line.trim()) {
                        Ok(v) => v,
                        Err(e) => {
                            let _ = write_half.write_all(format!("{}\n", json!({"error": e.to_string()})).as_bytes()).await;
                            return;
                        }
                    };
                    if req.get("token").and_then(Value::as_str) != Some(expected_token.as_str()) {
                        let _ = write_half.write_all(format!("{}\n", json!({"error": "unauthorized"})).as_bytes()).await;
                        return;
                    }
                    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    let wire_id = format!("bifrost:{}", seq_c.fetch_add(1, Ordering::SeqCst));

                    if op == "isAttached" {
                        let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(0);
                        let attached = attached_c.lock().contains(&tab_id);
                        let reply = json!({
                            "jsonrpc": "2.0",
                            "id": wire_id,
                            "result": { "attached": attached },
                        });
                        let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                        let _ = write_half.flush().await;
                        return;
                    }

                    if op == "drainEvents" {
                        let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(0);
                        let buffered: Vec<Value> = events_c
                            .lock()
                            .remove(&tab_id)
                            .map(|d| d.into_iter().collect())
                            .unwrap_or_default();
                        if !buffered.is_empty() || mode == BridgeProtocolMode::CodexCompat {
                            let reply = json!({
                                "jsonrpc": "2.0",
                                "id": wire_id,
                                "result": { "events": buffered },
                            });
                            let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                            let _ = write_half.flush().await;
                            return;
                        }
                    }

                    let tid = turn_id_c.lock().clone();
                    let wire_msg = build_extension_wire_request(mode, &wire_id, op, &params, &sid, &tid);

                    let (tx, rx) = oneshot::channel();
                    pending_c.lock().insert(wire_id.clone(), tx);
                    let write_res = {
                        let mut out = stdout_c.lock();
                        write_native_message(&mut *out, &wire_msg)
                    };
                    if let Err(e) = write_res {
                        pending_c.lock().remove(&wire_id);
                        let _ = write_half.write_all(format!("{}\n", json!({"error": e.to_string()})).as_bytes()).await;
                        return;
                    }
                    let reply = match tokio::time::timeout(request_timeout, rx).await {
                        Ok(Ok(val)) => val,
                        _ => {
                            pending_c.lock().remove(&wire_id);
                            json!({"error": format!("extension timed out handling '{op}'")})
                        }
                    };
                    let err_val = reply.get("error").filter(|v| !v.is_null());
                    if err_val.is_none() {
                        if matches!(op, "attach" | "executeCdp") {
                            if let Some(tab_id) = params.get("tabId").and_then(Value::as_i64) {
                                attached_c.lock().insert(tab_id);
                            }
                        } else if matches!(op, "closeTab" | "detach") {
                            if let Some(tab_id) = params.get("tabId").and_then(Value::as_i64) {
                                attached_c.lock().remove(&tab_id);
                                events_c.lock().remove(&tab_id);
                            }
                        } else if op == "finalizeTabs" && mode == BridgeProtocolMode::CodexCompat {
                            let keep_ids: HashSet<i64> = params
                                .get("keep")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(|entry| entry.get("tabId").and_then(Value::as_i64))
                                .collect();
                            attached_c.lock().clear();
                            events_c.lock().retain(|tab_id, _| keep_ids.contains(tab_id));
                            let mut guard = turn_id_c.lock();
                            if *guard == tid {
                                *guard = uuid::Uuid::new_v4().to_string();
                            }
                        }
                    } else if matches!(op, "executeCdp" | "closeTab" | "attach") {
                        if let (Some(tab_id), Some(err_v)) =
                            (params.get("tabId").and_then(Value::as_i64), err_val)
                        {
                            if is_extension_session_broken_error_msg(&err_v.to_string()) {
                                attached_c.lock().remove(&tab_id);
                            }
                        }
                    }
                    let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                    let _ = write_half.flush().await;
                });
            }
        }
    }

    if let Some(mut child) = upstream_child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = std::fs::remove_file(&ep_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use tempfile::tempdir;

    #[test]
    fn native_messaging_framing_roundtrip_and_bounds() {
        let mut buf = Vec::new();
        let msg = json!({"jsonrpc": "2.0", "id": "bifrost:1", "method": "ping"});
        write_native_message(&mut buf, &msg).expect("write");

        let mut cursor = Cursor::new(buf);
        let decoded = read_native_message(&mut cursor)
            .expect("read")
            .expect("some");
        assert_eq!(decoded, msg);
        assert!(read_native_message(&mut cursor).expect("eof").is_none());

        let mut zero_len = Cursor::new(vec![0u8, 0, 0, 0]);
        assert!(read_native_message(&mut zero_len).is_err());
    }

    #[test]
    fn extract_install_codex_compat_and_restore_lifecycle() {
        let dir = tempdir().unwrap();
        let browser_root = dir.path().join("fake-chrome");
        let host_dir = browser_root.join("NativeMessagingHosts");
        std::fs::create_dir_all(&host_dir).unwrap();

        // Seed an existing Codex native host manifest to verify backup + restore.
        let codex_manifest = host_dir.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
        let original_codex = json!({
            "name": CODEX_NATIVE_HOST_NAME,
            "path": "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT for Chrome",
            "type": "stdio",
            "allowed_origins": ["chrome-extension://hehggadaopoacecdllhhajmbjkdcmajg/"]
        })
        .to_string();
        std::fs::write(&codex_manifest, &original_codex).unwrap();

        let ext_dir = extract_bifrost_extension(dir.path()).expect("extract");
        assert!(ext_dir.join("manifest.json").exists());
        assert!(ext_dir.join("background.js").exists());
        assert!(ext_dir.join("README.txt").exists());

        let fake_exe = Path::new("/usr/local/bin/bifrost");
        let host_dirs = vec![("chrome".to_string(), host_dir.clone())];
        let written =
            install_bifrost_native_host_in_with_registry(dir.path(), fake_exe, &host_dirs, None)
                .expect("install");
        assert_eq!(written.len(), 1);
        let raw_bifrost = std::fs::read_to_string(&written[0]).unwrap();
        assert!(raw_bifrost.contains(BIFROST_EXTENSION_ID));

        let compat_written =
            enable_codex_compat_bridge_in_with_registry(dir.path(), fake_exe, &host_dirs, None)
                .expect("compat");
        assert_eq!(compat_written.len(), 1);
        assert!(std::fs::read_to_string(&codex_manifest)
            .unwrap()
            .contains("bifrost-codex-browser-host"));
        assert!(codex_backup_file_path(dir.path()).exists());

        let restored = restore_codex_native_host_in_with_registry(dir.path(), &host_dirs, None)
            .expect("restore");
        assert!(restored >= 1);
        assert_eq!(
            std::fs::read_to_string(&codex_manifest).unwrap(),
            original_codex
        );

        let removed_bifrost =
            uninstall_bifrost_native_host_in_with_registry(&host_dirs, None).expect("uninstall");
        assert_eq!(removed_bifrost, 1);
        assert!(!written[0].exists());

        // Verify Codex extension profile scanner.
        let ext_profile = browser_root
            .join("Default")
            .join("Extensions")
            .join(CODEX_EXTENSION_IDS[0]);
        std::fs::create_dir_all(&ext_profile).unwrap();
        assert!(detect_codex_extension_installed_in(&[browser_root]));
    }

    #[test]
    fn wire_request_translation_and_tab_normalization() {
        let req_b = build_extension_wire_request(
            BridgeProtocolMode::Bifrost,
            "bifrost:1",
            "executeCdp",
            &json!({"tabId": 7, "method": "Page.navigate", "params": {"url": "https://a.com"}}),
            "s1",
            "t1",
        );
        assert_eq!(req_b["method"], "executeCdp");
        assert_eq!(req_b["params"]["tabId"], 7);

        let req_c = build_extension_wire_request(
            BridgeProtocolMode::CodexCompat,
            "bifrost:2",
            "executeCdp",
            &json!({"tabId": 7, "method": "Page.navigate", "params": {"url": "https://a.com"}}),
            "s1",
            "t1",
        );
        assert_eq!(req_c["method"], "executeCdp");
        assert_eq!(req_c["params"]["target"]["tabId"], 7);
        assert_eq!(req_c["params"]["session_id"], "s1");
        assert_eq!(req_c["params"]["commandParams"]["url"], "https://a.com");
        assert!(req_c["params"].get("params").is_none());

        let list_c = build_extension_wire_request(
            BridgeProtocolMode::CodexCompat,
            "bifrost:3",
            "listTabs",
            &json!({}),
            "s1",
            "t1",
        );
        assert_eq!(list_c["method"], "getUserTabs");

        let tabs = normalize_extension_tabs(&json!({
            "tabs": [{"id": 12, "title": "Home", "url": "https://example.com"}]
        }));
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].id, "12");
        assert_eq!(tabs[0].title, "Home");

        std::env::set_var("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
        assert!(open_local_path(Path::new("/tmp")).is_ok());
        std::env::remove_var("BIFROST_AUTOMATION_DRY_RUN_OPEN");
    }

    #[tokio::test]
    async fn extension_bridge_client_talks_to_mock_tcp_bridge() {
        let dir = tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = "tok-123".to_string();

        let ep_path = bridge_endpoint_file_path(dir.path());
        std::fs::create_dir_all(ep_path.parent().unwrap()).unwrap();
        std::fs::write(
            &ep_path,
            serde_json::to_string(&BridgeEndpointFile {
                port,
                token: token.clone(),
                mode: BridgeProtocolMode::Bifrost,
                pid: std::process::id(),
            })
            .unwrap(),
        )
        .unwrap();

        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut reader = BufReader::new(r);
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line).await;
                    let req: Value = serde_json::from_str(line.trim()).unwrap();
                    let resp = if req["op"] == "ping" {
                        json!({"jsonrpc": "2.0", "id": "1", "result": {"ok": true}})
                    } else if req["op"] == "fail" {
                        json!({"jsonrpc": "2.0", "id": "2", "error": {"code": -1, "message": "boom"}})
                    } else {
                        json!({"jsonrpc": "2.0", "id": "3", "result": {"tabs": [{"id": "5", "title": "T", "url": "https://x.com"}]}})
                    };
                    let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
                });
            }
        });

        let client = ExtensionBridgeClient::load_from(dir.path()).expect("load");
        assert!(client.ping().await);
        let tabs_val = client.call("listTabs", json!({})).await.expect("listTabs");
        assert_eq!(normalize_extension_tabs(&tabs_val).len(), 1);
        assert!(client.call("fail", json!({})).await.is_err());

        let status = probe_extension_bridge_status(dir.path()).await;
        assert!(status.bridge_connected);
        assert_eq!(status.bridge_mode, Some(BridgeProtocolMode::Bifrost));
    }
}
