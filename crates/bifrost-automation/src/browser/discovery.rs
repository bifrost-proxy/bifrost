use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AutomationError, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledBrowser {
    pub family: String,
    pub name: String,
    pub executable_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdpVersionInfo {
    #[serde(rename = "Browser", default)]
    pub browser: String,
    #[serde(rename = "User-Agent", default)]
    pub user_agent: String,
    #[serde(rename = "Protocol-Version", default)]
    pub protocol_version: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    pub ws_debugger_url: Option<String>,
}

pub fn is_headless_signature(browser: Option<&str>, user_agent: Option<&str>) -> bool {
    browser
        .map(|s| s.to_ascii_lowercase().contains("headless"))
        .unwrap_or(false)
        || user_agent
            .map(|s| s.to_ascii_lowercase().contains("headless"))
            .unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdpTargetInfo {
    pub id: String,
    #[serde(rename = "type", default)]
    pub target_type: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    pub ws_debugger_url: Option<String>,
}

pub fn candidate_browser_paths() -> Vec<(&'static str, &'static str, &'static str)> {
    #[cfg(target_os = "macos")]
    {
        vec![
            (
                "chrome",
                "Google Chrome",
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            ),
            (
                "edge",
                "Microsoft Edge",
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            ),
            (
                "chromium",
                "Chromium",
                "/Applications/Chromium.app/Contents/MacOS/Chromium",
            ),
            (
                "brave",
                "Brave Browser",
                "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            ),
        ]
    }
    #[cfg(target_os = "linux")]
    {
        vec![
            ("chrome", "Google Chrome", "/usr/bin/google-chrome"),
            (
                "chrome",
                "Google Chrome Stable",
                "/usr/bin/google-chrome-stable",
            ),
            ("chromium", "Chromium", "/usr/bin/chromium"),
            ("chromium", "Chromium Browser", "/usr/bin/chromium-browser"),
            ("edge", "Microsoft Edge", "/usr/bin/microsoft-edge"),
            ("brave", "Brave Browser", "/usr/bin/brave-browser"),
        ]
    }
    #[cfg(target_os = "windows")]
    {
        vec![
            (
                "chrome",
                "Google Chrome",
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            ),
            (
                "chrome",
                "Google Chrome (x86)",
                r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            ),
            (
                "edge",
                "Microsoft Edge",
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            ),
            (
                "edge",
                "Microsoft Edge (x64)",
                r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            ),
        ]
    }
}

pub fn detect_installed_browsers() -> Vec<InstalledBrowser> {
    candidate_browser_paths()
        .into_iter()
        .filter(|(_, _, p)| Path::new(p).exists())
        .map(|(family, name, path)| InstalledBrowser {
            family: family.to_string(),
            name: name.to_string(),
            executable_path: path.to_string(),
        })
        .collect()
}

fn looks_like_explicit_executable_path(pref: &str) -> bool {
    Path::new(pref).is_absolute()
        || pref.contains('/')
        || pref.contains('\\')
        || pref.starts_with('.')
}

pub fn select_browser_executable(
    preferred: &str,
    installed: &[InstalledBrowser],
) -> Result<PathBuf> {
    let pref = preferred.trim();
    if !pref.is_empty() && pref != "auto" {
        if Path::new(pref).exists() {
            return Ok(PathBuf::from(pref));
        }
        if looks_like_explicit_executable_path(pref) {
            return Err(AutomationError::NotFound(format!(
                "configured preferred_browser executable does not exist: {pref}"
            )));
        }
        let lower = pref.to_ascii_lowercase();
        if let Some(found) = installed.iter().find(|b| {
            b.family.eq_ignore_ascii_case(&lower) || b.name.to_ascii_lowercase().contains(&lower)
        }) {
            return Ok(PathBuf::from(&found.executable_path));
        }
    }

    if let Some(first) = installed.first() {
        return Ok(PathBuf::from(&first.executable_path));
    }

    Err(AutomationError::NotFound(
        "no Chromium-based browser (Chrome, Edge, Chromium, Brave) found on this machine"
            .to_string(),
    ))
}

pub fn build_managed_launch_args(
    cdp_port: u16,
    profile_dir: &Path,
    proxy_port: Option<u16>,
    headless: bool,
    initial_url: Option<&str>,
) -> Vec<String> {
    build_managed_launch_args_with_spki(
        cdp_port,
        profile_dir,
        proxy_port,
        None,
        headless,
        initial_url,
    )
}

pub fn build_managed_launch_args_with_spki(
    cdp_port: u16,
    profile_dir: &Path,
    proxy_port: Option<u16>,
    ca_spki_hash: Option<&str>,
    headless: bool,
    initial_url: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        format!("--remote-debugging-port={cdp_port}"),
        "--remote-debugging-address=127.0.0.1".to_string(),
        format!("--user-data-dir={}", profile_dir.display()),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
    ];
    if let Some(p) = proxy_port {
        args.push(format!("--proxy-server=http://127.0.0.1:{p}"));
        if let Some(spki) = ca_spki_hash.map(str::trim).filter(|s| !s.is_empty()) {
            args.push(format!("--ignore-certificate-errors-spki-list={spki}"));
        }
    }
    if headless {
        args.push("--headless=new".to_string());
        args.push("--disable-gpu".to_string());
        // A locked macOS session can stop the display clock. Headless Chrome
        // otherwise waits indefinitely for a frame on input and screenshots.
        #[cfg(target_os = "macos")]
        args.push("--disable-frame-rate-limit".to_string());
    }
    args.push(initial_url.unwrap_or("about:blank").to_string());
    args
}

/// Builds Chromium launch arguments that reuse the user's default profile
/// (omitting `--user-data-dir`) instead of creating a clean isolated profile directory.
pub fn build_default_profile_launch_args(
    cdp_port: u16,
    profile_directory: Option<&str>,
    proxy_port: Option<u16>,
    headless: bool,
    initial_url: Option<&str>,
) -> Vec<String> {
    build_default_profile_launch_args_with_spki(
        cdp_port,
        profile_directory,
        proxy_port,
        None,
        headless,
        initial_url,
    )
}

pub fn build_default_profile_launch_args_with_spki(
    cdp_port: u16,
    profile_directory: Option<&str>,
    proxy_port: Option<u16>,
    ca_spki_hash: Option<&str>,
    headless: bool,
    initial_url: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        format!("--remote-debugging-port={cdp_port}"),
        "--remote-debugging-address=127.0.0.1".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
    ];
    if let Some(dir) = profile_directory.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(format!("--profile-directory={dir}"));
    }
    if let Some(p) = proxy_port {
        args.push(format!("--proxy-server=http://127.0.0.1:{p}"));
        if let Some(spki) = ca_spki_hash.map(str::trim).filter(|s| !s.is_empty()) {
            args.push(format!("--ignore-certificate-errors-spki-list={spki}"));
        }
    }
    if headless {
        args.push("--headless=new".to_string());
        args.push("--disable-gpu".to_string());
        #[cfg(target_os = "macos")]
        args.push("--disable-frame-rate-limit".to_string());
    }
    if let Some(url) = initial_url.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(url.to_string());
    }
    args
}

pub fn normalize_cdp_endpoint(explicit: Option<&str>, managed_port: u16) -> String {
    if let Some(ep) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        ep.trim_end_matches('/').to_string()
    } else {
        format!("http://127.0.0.1:{managed_port}")
    }
}

#[derive(Clone)]
pub struct CdpHttpClient {
    http: reqwest::Client,
}

impl Default for CdpHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl CdpHttpClient {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self { http }
    }

    pub async fn probe_version(&self, endpoint: &str) -> Result<CdpVersionInfo> {
        let url = format!("{}/json/version", endpoint.trim_end_matches('/'));
        let resp = self.http.get(&url).send().await.map_err(|e| {
            AutomationError::BrowserCdp(format!("CDP version probe failed ({url}): {e}"))
        })?;
        if !resp.status().is_success() {
            return Err(AutomationError::BrowserCdp(format!(
                "CDP version probe returned status {}",
                resp.status()
            )));
        }
        let bytes = resp.bytes().await.map_err(|e| {
            AutomationError::BrowserCdp(format!("read CDP version body failed: {e}"))
        })?;
        serde_json::from_slice::<CdpVersionInfo>(&bytes)
            .map_err(|e| AutomationError::BrowserCdp(format!("invalid CDP version JSON: {e}")))
    }

    pub async fn list_tabs(&self, endpoint: &str) -> Result<Vec<CdpTargetInfo>> {
        let url = format!("{}/json/list", endpoint.trim_end_matches('/'));
        let resp = self.http.get(&url).send().await.map_err(|e| {
            AutomationError::BrowserCdp(format!("CDP tab list failed ({url}): {e}"))
        })?;
        if !resp.status().is_success() {
            return Err(AutomationError::BrowserCdp(format!(
                "CDP tab list returned status {}",
                resp.status()
            )));
        }
        let bytes = resp.bytes().await.map_err(|e| {
            AutomationError::BrowserCdp(format!("read CDP tab list body failed: {e}"))
        })?;
        let targets = serde_json::from_slice::<Vec<CdpTargetInfo>>(&bytes)
            .map_err(|e| AutomationError::BrowserCdp(format!("invalid CDP tab list JSON: {e}")))?;
        Ok(targets
            .into_iter()
            .filter(|t| t.target_type == "page")
            .collect())
    }

    pub async fn open_tab(&self, endpoint: &str, target_url: &str) -> Result<CdpTargetInfo> {
        let encoded =
            url::form_urlencoded::byte_serialize(target_url.as_bytes()).collect::<String>();
        let url = format!("{}/json/new?{encoded}", endpoint.trim_end_matches('/'));
        let resp = self.http.put(&url).send().await.map_err(|e| {
            AutomationError::BrowserCdp(format!("CDP open tab failed ({url}): {e}"))
        })?;
        let resp = if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED {
            self.http.get(&url).send().await.map_err(|e| {
                AutomationError::BrowserCdp(format!("CDP open tab fallback failed: {e}"))
            })?
        } else {
            resp
        };
        if !resp.status().is_success() {
            return Err(AutomationError::BrowserCdp(format!(
                "CDP open tab returned status {}",
                resp.status()
            )));
        }
        let bytes = resp.bytes().await.map_err(|e| {
            AutomationError::BrowserCdp(format!("read CDP new tab body failed: {e}"))
        })?;
        serde_json::from_slice::<CdpTargetInfo>(&bytes)
            .map_err(|e| AutomationError::BrowserCdp(format!("invalid CDP new tab JSON: {e}")))
    }

    pub async fn close_tab(&self, endpoint: &str, tab_id: &str) -> Result<Value> {
        let url = format!("{}/json/close/{tab_id}", endpoint.trim_end_matches('/'));
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AutomationError::BrowserCdp(format!("CDP close tab failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(AutomationError::BrowserCdp(format!(
                "CDP close tab returned status {}",
                resp.status()
            )));
        }
        let body = resp.text().await.unwrap_or_default();
        Ok(serde_json::json!({ "closed": tab_id, "response": body }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevToolsActivePortInfo {
    pub browser_name: String,
    pub port: u16,
    pub ws_url: String,
    pub http_endpoint: String,
    pub file_path: String,
}

/// Parses Chrome/Edge's `DevToolsActivePort` file (`<port>\n<ws_path>`), generated when
/// `chrome://inspect/#remote-debugging` or `--remote-debugging-port` is enabled.
pub fn parse_devtools_active_port(
    content: &str,
    browser_name: &str,
    file_path: &Path,
) -> Option<DevToolsActivePortInfo> {
    let mut lines = content.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    if port == 0 {
        return None;
    }
    let ws_path = lines.next().unwrap_or("/devtools/browser");
    let normalized_path = if ws_path.starts_with('/') {
        ws_path.to_string()
    } else {
        format!("/{ws_path}")
    };
    Some(DevToolsActivePortInfo {
        browser_name: browser_name.to_string(),
        port,
        ws_url: format!("ws://127.0.0.1:{port}{normalized_path}"),
        http_endpoint: format!("http://127.0.0.1:{port}"),
        file_path: file_path.display().to_string(),
    })
}

fn candidate_user_data_dirs() -> Vec<(&'static str, PathBuf)> {
    let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
    else {
        return Vec::new();
    };
    #[cfg(target_os = "macos")]
    {
        let app_support = home.join("Library/Application Support");
        vec![
            ("Google Chrome", app_support.join("Google/Chrome")),
            ("Microsoft Edge", app_support.join("Microsoft Edge")),
            ("Chromium", app_support.join("Chromium")),
            (
                "Brave Browser",
                app_support.join("BraveSoftware/Brave-Browser"),
            ),
        ]
    }
    #[cfg(target_os = "linux")]
    {
        let cfg = home.join(".config");
        vec![
            ("Google Chrome", cfg.join("google-chrome")),
            ("Microsoft Edge", cfg.join("microsoft-edge")),
            ("Chromium", cfg.join("chromium")),
            ("Brave Browser", cfg.join("BraveSoftware/Brave-Browser")),
        ]
    }
    #[cfg(target_os = "windows")]
    {
        let local = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Local"));
        vec![
            ("Google Chrome", local.join("Google/Chrome/User Data")),
            ("Microsoft Edge", local.join("Microsoft/Edge/User Data")),
            ("Chromium", local.join("Chromium/User Data")),
            (
                "Brave Browser",
                local.join("BraveSoftware/Brave-Browser/User Data"),
            ),
        ]
    }
}

/// Discovers active `DevToolsActivePort` files written by daily Chrome/Edge/Brave/Chromium
/// browsers when built-in remote debugging (`chrome://inspect/#remote-debugging`) is enabled.
pub fn discover_devtools_active_ports() -> Vec<DevToolsActivePortInfo> {
    let dirs = candidate_user_data_dirs();
    discover_devtools_active_ports_in(&dirs)
}

pub(crate) fn discover_devtools_active_ports_in(
    dirs: &[(&str, PathBuf)],
) -> Vec<DevToolsActivePortInfo> {
    let mut found = Vec::new();
    for (name, dir) in dirs {
        let port_file = dir.join("DevToolsActivePort");
        if let Ok(content) = std::fs::read_to_string(&port_file) {
            if let Some(info) = parse_devtools_active_port(&content, name, &port_file) {
                found.push(info);
            }
        }
    }
    found
}

/// Detects whether OpenAI Codex's Chrome extension Native Messaging Host manifest
/// (`com.openai.codexextension.json`) is installed on this machine.
/// Note: OpenAI's `ChatGPT for Chrome` binary enforces macOS Team ID (`2DC432GLL2`) peer
/// verification on `/tmp/codex-browser-use/*.sock`, so external processes cannot directly
/// share its Unix socket; Chrome's built-in `chrome://inspect/#remote-debugging`
/// (`DevToolsActivePort`) provides a zero-plugin, standard CDP alternative.
pub fn detect_codex_extension_host() -> bool {
    if let Some(override_dir) = std::env::var_os("BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    {
        return override_dir
            .join(format!(
                "{}.json",
                crate::browser::extension::CODEX_NATIVE_HOST_NAME
            ))
            .is_file();
    }
    let dirs = candidate_user_data_dirs();
    detect_codex_extension_host_in_with_registry(
        &dirs,
        crate::browser::extension::default_native_host_registry(),
    )
}

#[cfg(test)]
pub(crate) fn detect_codex_extension_host_in(dirs: &[(&str, PathBuf)]) -> bool {
    detect_codex_extension_host_in_with_registry(dirs, None)
}

pub(crate) fn detect_codex_extension_host_in_with_registry(
    dirs: &[(&str, PathBuf)],
    registry: Option<&dyn crate::browser::extension::NativeHostRegistry>,
) -> bool {
    if let Some(reg) = registry {
        for browser in ["chrome", "edge"] {
            if let Some(subkey) = crate::browser::extension::windows_native_host_registry_subkey(
                browser,
                crate::browser::extension::CODEX_NATIVE_HOST_NAME,
            ) {
                if let Ok(Some(path_str)) = reg.read_default_value(&subkey) {
                    let clean = path_str.trim().trim_matches('"').trim();
                    if !clean.is_empty() && Path::new(clean).is_file() {
                        return true;
                    }
                }
            }
        }
        return false;
    }
    for (_, dir) in dirs {
        let manifest = dir
            .join("NativeMessagingHosts")
            .join("com.openai.codexextension.json");
        if manifest.exists() {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProfileInfo {
    pub browser: String,
    pub profile_dir: String,
    pub display_name: String,
    pub user_name: String,
    pub user_data_dir: String,
    pub has_devtools_port: bool,
}

/// Discovers Chromium browser profiles from `<user_data_dir>/Local State` (`profile.info_cache`)
/// across all known installed Chromium browser user-data directories on this machine.
pub fn discover_browser_profiles() -> Vec<BrowserProfileInfo> {
    let roots: Vec<(String, PathBuf)> = candidate_user_data_dirs()
        .into_iter()
        .map(|(name, dir)| (name.to_string(), dir))
        .collect();
    discover_browser_profiles_in(&roots)
}

/// Discovers browser profiles from `<root>/Local State` JSON (`profile.info_cache`)
/// across the supplied `(browser_name, user_data_dir)` roots.
pub fn discover_browser_profiles_in(roots: &[(String, PathBuf)]) -> Vec<BrowserProfileInfo> {
    let mut profiles = Vec::new();
    for (browser, root) in roots {
        let local_state_path = root.join("Local State");
        let Ok(raw) = std::fs::read_to_string(&local_state_path) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(cache) = parsed
            .pointer("/profile/info_cache")
            .and_then(Value::as_object)
        else {
            continue;
        };
        let has_devtools_port = root.join("DevToolsActivePort").is_file();
        let user_data_dir = root.display().to_string();
        for (profile_dir, entry) in cache {
            let display_name = entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(profile_dir.as_str())
                .to_string();
            let user_name = entry
                .get("user_name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            profiles.push(BrowserProfileInfo {
                browser: browser.clone(),
                profile_dir: profile_dir.clone(),
                display_name,
                user_name,
                user_data_dir: user_data_dir.clone(),
                has_devtools_port,
            });
        }
    }
    profiles.sort_by(|a, b| {
        a.browser
            .cmp(&b.browser)
            .then_with(|| a.profile_dir.cmp(&b.profile_dir))
    });
    profiles
}

const WEBKIT_TO_UNIX_EPOCH_MS: i64 = 11_644_473_600_000;
const MAX_HISTORY_LIMIT: usize = 200;
const MAX_HISTORY_FETCH_ROWS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserHistoryEntry {
    pub browser: String,
    pub profile: String,
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    pub last_visit_ms: i64,
}

#[derive(Debug, Deserialize)]
struct RawHistoryRow {
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    visit_count: i64,
    #[serde(default)]
    last_visit_time: i64,
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn parse_history_scope(args: &Value) -> Result<&'static str> {
    let raw = args
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tab");
    match raw.to_ascii_lowercase().as_str() {
        "tab" => Ok("tab"),
        "browser" => Ok("browser"),
        "all" => Ok("all"),
        other => Err(AutomationError::InvalidArgument(format!(
            "unsupported history scope '{other}' (expected 'tab', 'browser', or 'all')"
        ))),
    }
}

pub(crate) fn webkit_micros_to_unix_ms(last_visit_time: i64) -> i64 {
    if last_visit_time <= 0 {
        0
    } else {
        (last_visit_time / 1000).saturating_sub(WEBKIT_TO_UNIX_EPOCH_MS)
    }
}

pub(crate) fn is_chromium_profile_dir(name: &str) -> bool {
    name == "Default" || name.starts_with("Profile ")
}

pub(crate) fn parse_history_sqlite_json(
    raw: &str,
    browser: &str,
    profile: &str,
) -> Vec<BrowserHistoryEntry> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(rows) = serde_json::from_str::<Vec<RawHistoryRow>>(trimmed) else {
        return Vec::new();
    };
    rows.into_iter()
        .filter(|r| !r.url.trim().is_empty())
        .map(|r| BrowserHistoryEntry {
            browser: browser.to_string(),
            profile: profile.to_string(),
            url: r.url,
            title: r.title.unwrap_or_default(),
            visit_count: r.visit_count,
            last_visit_ms: webkit_micros_to_unix_ms(r.last_visit_time),
        })
        .collect()
}

pub(crate) fn filter_and_sort_history_entries(
    mut entries: Vec<BrowserHistoryEntry>,
    query: Option<&str>,
    limit: usize,
) -> Vec<BrowserHistoryEntry> {
    if let Some(q) = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
    {
        entries.retain(|e| {
            e.url.to_ascii_lowercase().contains(&q) || e.title.to_ascii_lowercase().contains(&q)
        });
    }
    entries.sort_by(|a, b| {
        b.last_visit_ms
            .cmp(&a.last_visit_ms)
            .then_with(|| b.visit_count.cmp(&a.visit_count))
            .then_with(|| a.url.cmp(&b.url))
    });
    entries.truncate(limit.clamp(1, MAX_HISTORY_LIMIT));
    entries
}

fn read_history_sqlite_with_bin_checked(
    sqlite_bin: &str,
    history_path: &Path,
    browser: &str,
    profile: &str,
    fetch_limit: usize,
) -> (Vec<BrowserHistoryEntry>, Option<String>) {
    let tmp_path =
        std::env::temp_dir().join(format!("bifrost-hist-{}.sqlite", uuid::Uuid::new_v4()));
    if let Err(e) = std::fs::copy(history_path, &tmp_path) {
        return (
            Vec::new(),
            Some(format!(
                "{browser}/{profile}: failed to copy History DB ({e})"
            )),
        );
    }
    let _guard = TempFileGuard(tmp_path.clone());
    let sql = format!(
        "SELECT url, title, visit_count, last_visit_time FROM urls ORDER BY last_visit_time DESC LIMIT {};",
        fetch_limit.clamp(1, MAX_HISTORY_FETCH_ROWS)
    );
    let output = match std::process::Command::new(sqlite_bin)
        .arg("-json")
        .arg(&tmp_path)
        .arg(&sql)
        .output()
    {
        Ok(o) => o,
        Err(e) => {
            return (
                Vec::new(),
                Some(format!(
                    "{browser}/{profile}: failed to invoke '{sqlite_bin}' ({e})"
                )),
            );
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return (
            Vec::new(),
            Some(format!(
                "{browser}/{profile}: sqlite3 query failed ({})",
                if stderr.is_empty() {
                    output.status.to_string()
                } else {
                    stderr.chars().take(120).collect()
                }
            )),
        );
    }
    (
        parse_history_sqlite_json(&String::from_utf8_lossy(&output.stdout), browser, profile),
        None,
    )
}

#[cfg(test)]
fn read_history_sqlite_with_bin(
    sqlite_bin: &str,
    history_path: &Path,
    browser: &str,
    profile: &str,
    fetch_limit: usize,
) -> Vec<BrowserHistoryEntry> {
    read_history_sqlite_with_bin_checked(sqlite_bin, history_path, browser, profile, fetch_limit).0
}

pub fn query_browser_history_in_with_warnings(
    roots: &[(String, PathBuf)],
    query: Option<&str>,
    limit: usize,
) -> (Vec<BrowserHistoryEntry>, Vec<String>) {
    let clamped_limit = limit.clamp(1, MAX_HISTORY_LIMIT);
    let fetch_limit = clamped_limit
        .saturating_mul(4)
        .clamp(1, MAX_HISTORY_FETCH_ROWS);
    let mut entries = Vec::new();
    let mut warnings = Vec::new();
    for (browser, root) in roots {
        let Ok(read_dir) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(profile_name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if !is_chromium_profile_dir(&profile_name) {
                continue;
            }
            let history_path = path.join("History");
            if !history_path.is_file() {
                continue;
            }
            let (rows, warn) = read_history_sqlite_with_bin_checked(
                "sqlite3",
                &history_path,
                browser,
                &profile_name,
                fetch_limit,
            );
            entries.extend(rows);
            if let Some(w) = warn {
                if warnings.len() < 5 {
                    warnings.push(w);
                }
            }
        }
    }
    (
        filter_and_sort_history_entries(entries, query, clamped_limit),
        warnings,
    )
}

/// Queries Chromium/Edge `History` SQLite databases across `Default` and `Profile *`
/// subdirectories under the supplied `(browser_name, user_data_dir)` roots.
/// Copies each `History` file to a short-lived temp file before reading so a running
/// browser's SQLite lock is never contended, and filters `query` in Rust with zero SQL injection risk.
pub fn query_browser_history_in(
    roots: &[(String, PathBuf)],
    query: Option<&str>,
    limit: usize,
) -> Vec<BrowserHistoryEntry> {
    query_browser_history_in_with_warnings(roots, query, limit).0
}

pub fn query_browser_history_with_warnings(
    query: Option<&str>,
    limit: usize,
) -> (Vec<BrowserHistoryEntry>, Vec<String>) {
    let roots: Vec<(String, PathBuf)> = candidate_user_data_dirs()
        .into_iter()
        .map(|(name, dir)| (name.to_string(), dir))
        .collect();
    query_browser_history_in_with_warnings(&roots, query, limit)
}

/// Queries Chromium/Edge browser-wide navigation history across all known local user-data directories.
pub fn query_browser_history(query: Option<&str>, limit: usize) -> Vec<BrowserHistoryEntry> {
    query_browser_history_with_warnings(query, limit).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_preferred_browser_and_builds_args() {
        let installed = vec![
            InstalledBrowser {
                family: "chrome".to_string(),
                name: "Google Chrome".to_string(),
                executable_path: "/opt/chrome".to_string(),
            },
            InstalledBrowser {
                family: "edge".to_string(),
                name: "Microsoft Edge".to_string(),
                executable_path: "/opt/edge".to_string(),
            },
        ];

        assert_eq!(
            select_browser_executable("auto", &installed).unwrap(),
            PathBuf::from("/opt/chrome")
        );
        assert_eq!(
            select_browser_executable("edge", &installed).unwrap(),
            PathBuf::from("/opt/edge")
        );
        assert!(select_browser_executable("auto", &[]).is_err());
        assert!(
            select_browser_executable("/nonexistent/bifrost-test-browser-bin", &installed).is_err()
        );
        assert!(
            select_browser_executable(r"C:\nonexistent\bifrost-test-browser.exe", &installed)
                .is_err()
        );
        assert!(select_browser_executable("./nonexistent-browser-bin", &installed).is_err());

        let args = build_managed_launch_args(
            9333,
            Path::new("/tmp/profile"),
            Some(9900),
            true,
            Some("https://example.com"),
        );
        assert!(args.contains(&"--remote-debugging-port=9333".to_string()));
        assert!(args.contains(&"--proxy-server=http://127.0.0.1:9900".to_string()));
        assert!(args.contains(&"--headless=new".to_string()));
        assert_eq!(
            args.iter().any(|arg| arg == "--disable-frame-rate-limit"),
            cfg!(target_os = "macos")
        );
        let visible = build_managed_launch_args(9333, Path::new("test"), None, false, None);
        assert!(!visible
            .iter()
            .any(|arg| arg == "--disable-frame-rate-limit"));
        assert_eq!(args.last().map(String::as_str), Some("https://example.com"));

        assert_eq!(
            normalize_cdp_endpoint(Some("http://127.0.0.1:9222/"), 9333),
            "http://127.0.0.1:9222"
        );
        assert_eq!(normalize_cdp_endpoint(None, 9333), "http://127.0.0.1:9333");
        let _ = detect_installed_browsers();
        let _ = discover_devtools_active_ports();
        let _ = detect_codex_extension_host();
        let _ = CdpHttpClient::default();

        let parsed = parse_devtools_active_port(
            "9222\n/devtools/browser/abc-123\n",
            "Google Chrome",
            Path::new("/tmp/DevToolsActivePort"),
        )
        .expect("valid DevToolsActivePort");
        assert_eq!(parsed.port, 9222);
        assert_eq!(
            parsed.ws_url,
            "ws://127.0.0.1:9222/devtools/browser/abc-123"
        );
        assert_eq!(parsed.http_endpoint, "http://127.0.0.1:9222");
        assert!(parse_devtools_active_port("", "Chrome", Path::new("/tmp/x")).is_none());
        assert!(parse_devtools_active_port("0\n/x", "Chrome", Path::new("/tmp/x")).is_none());
    }

    #[tokio::test]
    async fn cdp_http_client_handles_http_errors_and_405_fallback() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");
                    let resp = if path.starts_with("/json/new") && method == "PUT" {
                        "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else if path.starts_with("/json/new") && method == "GET" {
                        let body =
                            r#"{"id":"t9","type":"page","title":"Fallback","url":"about:blank"}"#;
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    } else {
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 3\r\nConnection: close\r\n\r\nerr".to_string()
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let client = CdpHttpClient::new();
        let ep = format!("http://127.0.0.1:{}", addr.port());
        let opened = client
            .open_tab(&ep, "about:blank")
            .await
            .expect("405 fallback");
        assert_eq!(opened.id, "t9");
        assert!(client.probe_version(&ep).await.is_err());
        assert!(client.list_tabs(&ep).await.is_err());
        assert!(client.close_tab(&ep, "t9").await.is_err());
    }

    #[test]
    fn discovers_browser_profiles_from_local_state_and_handles_invalid_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let chrome_root = dir.path().join("Chrome");
        let edge_root = dir.path().join("Edge");
        let bad_json_root = dir.path().join("Broken");
        let no_cache_root = dir.path().join("NoCache");
        let missing_root = dir.path().join("Missing");
        std::fs::create_dir_all(&chrome_root).unwrap();
        std::fs::create_dir_all(&edge_root).unwrap();
        std::fs::create_dir_all(&bad_json_root).unwrap();
        std::fs::create_dir_all(&no_cache_root).unwrap();

        std::fs::write(
            chrome_root.join("Local State"),
            r#"{
                "profile": {
                    "info_cache": {
                        "Default": { "name": "Personal", "user_name": "alice@example.com" },
                        "Profile 1": { "name": "Work", "user_name": "alice@corp.test" },
                        "Profile 2": { "name": "   " }
                    }
                }
            }"#,
        )
        .unwrap();
        std::fs::write(
            chrome_root.join("DevToolsActivePort"),
            "9222\n/devtools/browser\n",
        )
        .unwrap();

        std::fs::write(
            edge_root.join("Local State"),
            r#"{ "profile": { "info_cache": { "Default": { "name": "Edge Main" } } } }"#,
        )
        .unwrap();
        std::fs::write(bad_json_root.join("Local State"), "{not valid json").unwrap();
        std::fs::write(no_cache_root.join("Local State"), r#"{"profile":{}}"#).unwrap();

        let roots = vec![
            ("Google Chrome".to_string(), chrome_root.clone()),
            ("Microsoft Edge".to_string(), edge_root.clone()),
            ("Broken".to_string(), bad_json_root),
            ("NoCache".to_string(), no_cache_root),
            ("Missing".to_string(), missing_root),
        ];

        let profiles = discover_browser_profiles_in(&roots);
        assert_eq!(profiles.len(), 4);
        assert_eq!(profiles[0].browser, "Google Chrome");
        assert_eq!(profiles[0].profile_dir, "Default");
        assert_eq!(profiles[0].display_name, "Personal");
        assert_eq!(profiles[0].user_name, "alice@example.com");
        assert!(profiles[0].has_devtools_port);
        assert_eq!(profiles[0].user_data_dir, chrome_root.display().to_string());

        assert_eq!(profiles[1].profile_dir, "Profile 1");
        assert_eq!(profiles[1].display_name, "Work");
        assert_eq!(profiles[1].user_name, "alice@corp.test");

        assert_eq!(profiles[2].profile_dir, "Profile 2");
        assert_eq!(profiles[2].display_name, "Profile 2");
        assert_eq!(profiles[2].user_name, "");

        assert_eq!(profiles[3].browser, "Microsoft Edge");
        assert_eq!(profiles[3].display_name, "Edge Main");
        assert!(!profiles[3].has_devtools_port);

        let _ = discover_browser_profiles();
    }

    #[test]
    fn browser_history_parsing_timestamps_scope_and_filtering() {
        assert_eq!(webkit_micros_to_unix_ms(0), 0);
        assert_eq!(webkit_micros_to_unix_ms(-5), 0);
        // 2024-01-18T00:00:00Z = 1_705_536_000_000 ms -> WebKit micros = (1_705_536_000_000 + 11_644_473_600_000) * 1000
        let sample_unix_ms = 1_705_536_000_000i64;
        let sample_webkit = (sample_unix_ms + WEBKIT_TO_UNIX_EPOCH_MS) * 1000;
        assert_eq!(webkit_micros_to_unix_ms(sample_webkit), sample_unix_ms);

        assert_eq!(parse_history_scope(&serde_json::json!({})).unwrap(), "tab");
        assert_eq!(
            parse_history_scope(&serde_json::json!({"scope": "  "})).unwrap(),
            "tab"
        );
        assert_eq!(
            parse_history_scope(&serde_json::json!({"scope": "Browser"})).unwrap(),
            "browser"
        );
        assert_eq!(
            parse_history_scope(&serde_json::json!({"scope": "ALL"})).unwrap(),
            "all"
        );
        assert!(parse_history_scope(&serde_json::json!({"scope": "bogus"})).is_err());

        assert!(is_chromium_profile_dir("Default"));
        assert!(is_chromium_profile_dir("Profile 1"));
        assert!(!is_chromium_profile_dir("System Profile"));

        assert!(parse_history_sqlite_json("", "Chrome", "Default").is_empty());
        assert!(parse_history_sqlite_json("not-json", "Chrome", "Default").is_empty());

        let raw_json = format!(
            r#"[
                {{"url":"https://github.com/bifrost-proxy/bifrost","title":"Bifrost Proxy","visit_count":12,"last_visit_time":{}}},
                {{"url":"https://docs.rs/tokio","title":null,"visit_count":3,"last_visit_time":{}}},
                {{"url":"   ","title":"Empty","visit_count":1,"last_visit_time":{}}}
            ]"#,
            sample_webkit + 5_000_000,
            sample_webkit,
            sample_webkit
        );
        let parsed = parse_history_sqlite_json(&raw_json, "Google Chrome", "Default");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].browser, "Google Chrome");
        assert_eq!(parsed[0].profile, "Default");
        assert_eq!(parsed[0].title, "Bifrost Proxy");
        assert_eq!(parsed[0].last_visit_ms, sample_unix_ms + 5_000);
        assert_eq!(parsed[1].title, "");

        let filtered = filter_and_sort_history_entries(parsed.clone(), Some("BIFROST"), 50);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].url, "https://github.com/bifrost-proxy/bifrost");

        let by_url = filter_and_sort_history_entries(parsed.clone(), Some("docs.rs"), 50);
        assert_eq!(by_url.len(), 1);
        assert_eq!(by_url[0].url, "https://docs.rs/tokio");

        let limited = filter_and_sort_history_entries(parsed, None, 0);
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].last_visit_ms, sample_unix_ms + 5_000);
    }

    #[test]
    fn queries_real_sqlite_history_dbs_and_degrades_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let chrome_root = dir.path().join("Chrome");
        let default_dir = chrome_root.join("Default");
        let prof1_dir = chrome_root.join("Profile 1");
        let ignored_dir = chrome_root.join("Guest Profile");
        let broken_dir = chrome_root.join("Profile 2");
        let missing_root = dir.path().join("Missing");
        std::fs::create_dir_all(&default_dir).unwrap();
        std::fs::create_dir_all(&prof1_dir).unwrap();
        std::fs::create_dir_all(&ignored_dir).unwrap();
        std::fs::create_dir_all(&broken_dir).unwrap();
        std::fs::write(chrome_root.join("Local State"), "{}").unwrap();
        std::fs::write(broken_dir.join("History"), b"not a sqlite database").unwrap();

        // Missing file and missing sqlite3 binary degrade gracefully.
        assert!(read_history_sqlite_with_bin(
            "sqlite3",
            &dir.path().join("does-not-exist"),
            "Chrome",
            "Default",
            10,
        )
        .is_empty());
        assert!(read_history_sqlite_with_bin(
            "nonexistent-sqlite3-bin-xyz",
            &broken_dir.join("History"),
            "Chrome",
            "Profile 2",
            10,
        )
        .is_empty());

        let has_sqlite3 = std::process::Command::new("sqlite3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());

        if has_sqlite3 {
            let t1 = (1_705_536_000_000i64 + WEBKIT_TO_UNIX_EPOCH_MS) * 1000;
            let t2 = (1_705_537_000_000i64 + WEBKIT_TO_UNIX_EPOCH_MS) * 1000;
            let t3 = (1_705_538_000_000i64 + WEBKIT_TO_UNIX_EPOCH_MS) * 1000;
            let init_sql_default = format!(
                "CREATE TABLE urls (id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR, visit_count INTEGER, last_visit_time INTEGER);\
                 INSERT INTO urls VALUES (1, 'https://example.com/old', 'Old Page', 2, {t1});\
                 INSERT INTO urls VALUES (2, 'https://github.com/rust-lang/rust', 'Rust Repo', 9, {t3});"
            );
            let init_sql_prof1 = format!(
                "CREATE TABLE urls (id INTEGER PRIMARY KEY, url LONGVARCHAR, title LONGVARCHAR, visit_count INTEGER, last_visit_time INTEGER);\
                 INSERT INTO urls VALUES (1, 'https://example.com/work', 'Work Dashboard', 4, {t2});"
            );
            assert!(std::process::Command::new("sqlite3")
                .arg(default_dir.join("History"))
                .arg(&init_sql_default)
                .status()
                .unwrap()
                .success());
            assert!(std::process::Command::new("sqlite3")
                .arg(prof1_dir.join("History"))
                .arg(&init_sql_prof1)
                .status()
                .unwrap()
                .success());
            assert!(std::process::Command::new("sqlite3")
                .arg(ignored_dir.join("History"))
                .arg(&init_sql_prof1)
                .status()
                .unwrap()
                .success());

            let roots = vec![
                ("Google Chrome".to_string(), chrome_root.clone()),
                ("Missing".to_string(), missing_root),
            ];
            let all = query_browser_history_in(&roots, None, 10);
            assert_eq!(all.len(), 3);
            assert_eq!(all[0].url, "https://github.com/rust-lang/rust");
            assert_eq!(all[0].profile, "Default");
            assert_eq!(all[1].url, "https://example.com/work");
            assert_eq!(all[1].profile, "Profile 1");
            assert_eq!(all[2].url, "https://example.com/old");

            let filtered = query_browser_history_in(&roots, Some("dashboard"), 10);
            assert_eq!(filtered.len(), 1);
            assert_eq!(filtered[0].title, "Work Dashboard");

            let top1 = query_browser_history_in(&roots, None, 1);
            assert_eq!(top1.len(), 1);
            assert_eq!(top1[0].url, "https://github.com/rust-lang/rust");
        }

        // Exercise host wrapper gracefully without asserting local machine browser state.
        let _ = query_browser_history(Some("__bifrost_nonexistent_history_marker__"), 5);
    }

    #[test]
    fn builds_default_profile_launch_args_without_isolated_user_data_dir() {
        let default_args = build_default_profile_launch_args(9222, None, None, false, None);
        assert!(default_args.contains(&"--remote-debugging-port=9222".to_string()));
        assert!(default_args.contains(&"--remote-debugging-address=127.0.0.1".to_string()));
        assert!(default_args.contains(&"--no-first-run".to_string()));
        assert!(default_args.contains(&"--no-default-browser-check".to_string()));
        assert!(!default_args
            .iter()
            .any(|arg| arg.starts_with("--user-data-dir=")));
        assert!(!default_args
            .iter()
            .any(|arg| arg == "--disable-background-networking"));
        assert!(!default_args.iter().any(|arg| arg == "about:blank"));

        let full_args = build_default_profile_launch_args_with_spki(
            9333,
            Some("Profile 1"),
            Some(9900),
            Some("SPKI_HASH=="),
            true,
            Some("https://example.com"),
        );
        assert!(!full_args
            .iter()
            .any(|arg| arg.starts_with("--user-data-dir=")));
        assert!(full_args.contains(&"--profile-directory=Profile 1".to_string()));
        assert!(full_args.contains(&"--proxy-server=http://127.0.0.1:9900".to_string()));
        assert!(
            full_args.contains(&"--ignore-certificate-errors-spki-list=SPKI_HASH==".to_string())
        );
        assert!(full_args.contains(&"--headless=new".to_string()));
        assert_eq!(
            full_args
                .iter()
                .any(|arg| arg == "--disable-frame-rate-limit"),
            cfg!(target_os = "macos")
        );
        assert_eq!(
            full_args.last().map(String::as_str),
            Some("https://example.com")
        );
    }
}
