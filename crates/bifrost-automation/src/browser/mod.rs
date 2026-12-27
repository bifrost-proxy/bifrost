pub mod cdp;
pub mod cdp_actions;
pub(crate) mod cdp_ax;
pub mod cdp_content;
pub(crate) mod cdp_dom;
pub(crate) mod cdp_events;
pub mod cdp_extra;
pub(crate) mod cdp_forms;
pub(crate) mod cdp_observability;
pub mod discovery;
pub mod extension;

#[cfg(test)]
mod audit_fixes_tests;
#[cfg(test)]
mod codex_compat_mock;
#[cfg(test)]
mod codex_compat_tests;
#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod extension_tests;
#[cfg(test)]
mod service_tests;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, info};

use crate::ax::AxSnapshot;
use crate::browser::cdp::{is_extension_session_broken_error, CdpSession};
use crate::browser::cdp_actions::{
    dispatch_tab_command, AxCaptureOptions, ResolvedTabIndices, DEFAULT_AX_MAX_DEPTH,
    DEFAULT_AX_MAX_NODES,
};
use crate::browser::cdp_extra::{ResolvedElementRef, DEFAULT_HISTORY_LIMIT};
use crate::browser::discovery::{
    build_managed_launch_args, detect_codex_extension_host, detect_installed_browsers,
    discover_browser_profiles, discover_devtools_active_ports, normalize_cdp_endpoint,
    parse_history_scope, select_browser_executable, CdpHttpClient, CdpTargetInfo,
    DevToolsActivePortInfo, InstalledBrowser,
};
use crate::browser::extension::{
    annotate_codex_dialog_error, is_codex_close_race_error, is_codex_dialog_cleanup_error,
    is_codex_not_attached_error, normalize_extension_tabs, probe_extension_bridge_status,
    BridgeProtocolMode, ExtensionBridgeClient, ExtensionBridgeStatus,
};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::policy::{
    browser_action_tier, enforce_origin_capability, enforce_origin_policy, enforce_scope,
    AbortSwitch, AutomationScope,
};

pub(crate) const EXTENSION_ENDPOINT_PREFIX: &str = "extension://";
const SESSION_IDLE_TTL: Duration = Duration::from_secs(120);

pub(crate) struct PooledSession {
    pub(crate) session: CdpSession,
    pub(crate) last_used: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserStatusReport {
    pub enabled: bool,
    pub endpoint: String,
    pub connected: bool,
    /// `bifrost_extension`, `codex_extension`, `http_cdp`, `devtools_active_port`, or `disconnected`.
    pub connection_mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    pub open_tabs: usize,
    pub installed_browsers: Vec<InstalledBrowser>,
    pub devtools_active_ports: Vec<DevToolsActivePortInfo>,
    pub codex_extension_detected: bool,
    pub extension: ExtensionBridgeStatus,
    pub setup_guidance: String,
    pub managed_profile_dir: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedDownloadDirs {
    #[serde(default)]
    default_dir: Option<String>,
    #[serde(default)]
    tabs: HashMap<String, String>,
}

pub(crate) fn download_dir_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("browser-download-dir.json")
}

fn load_persisted_download_dirs(data_dir: &Path) -> PersistedDownloadDirs {
    let path = download_dir_state_path(data_dir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedDownloadDirs>(&raw).ok())
        .unwrap_or_default()
}

fn save_persisted_download_dir(data_dir: &Path, tab_id: &str, download_dir: &str) {
    let mut state = load_persisted_download_dirs(data_dir);
    state.default_dir = Some(download_dir.to_string());
    state
        .tabs
        .insert(tab_id.to_string(), download_dir.to_string());
    let path = download_dir_state_path(data_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(&state) {
        let _ = std::fs::write(&path, raw);
    }
}

fn remove_persisted_tab_download_dir(data_dir: &Path, tab_id: &str) {
    let path = download_dir_state_path(data_dir);
    if !path.exists() {
        return;
    }
    let mut state = load_persisted_download_dirs(data_dir);
    if state.tabs.remove(tab_id).is_some() {
        if let Ok(raw) = serde_json::to_string_pretty(&state) {
            let _ = std::fs::write(&path, raw);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TabOrigin {
    User,
    Temporary,
}

pub struct BrowserService {
    http: CdpHttpClient,
    pub(crate) abort_switch: AbortSwitch,
    managed_child: Mutex<Option<Child>>,
    pub(crate) tab_snapshots: RwLock<HashMap<String, AxSnapshot>>,
    // A claim grants control, not permission to discard an existing page.
    claimed_tabs: RwLock<HashMap<(String, String), TabOrigin>>,
    pub(crate) configured_download_dirs: RwLock<HashMap<String, String>>,
    pub(crate) sessions: tokio::sync::Mutex<HashMap<String, PooledSession>>,
    /// Per-tab async locks keyed by `session_pool_key(endpoint, tab_id)`.
    /// Independent tabs acquire disjoint locks and execute CDP calls concurrently,
    /// while concurrent calls targeting the same tab serialize cleanly and reuse
    /// the pooled `CdpSession` instead of opening racing connections.
    tab_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    network_broadcasters: Mutex<
        HashMap<String, tokio::sync::broadcast::Sender<crate::browser::cdp::NetworkResponseEvent>>,
    >,
}

impl BrowserService {
    pub fn new(abort_switch: AbortSwitch) -> Self {
        Self {
            http: CdpHttpClient::new(),
            abort_switch,
            managed_child: Mutex::new(None),
            tab_snapshots: RwLock::new(HashMap::new()),
            claimed_tabs: RwLock::new(HashMap::new()),
            configured_download_dirs: RwLock::new(HashMap::new()),
            sessions: tokio::sync::Mutex::new(HashMap::new()),
            tab_locks: Mutex::new(HashMap::new()),
            network_broadcasters: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn tab_lock_for(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.tab_locks.lock();
        locks
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    pub fn has_persistent_state(&self) -> bool {
        !self.tab_snapshots.read().is_empty()
            || !self.claimed_tabs.read().is_empty()
            || !self.configured_download_dirs.read().is_empty()
    }

    fn claims_for(&self, endpoint: &str) -> HashSet<String> {
        self.claimed_tabs
            .read()
            .keys()
            .filter(|(ep, _)| ep == endpoint)
            .map(|(_, id)| id.clone())
            .collect()
    }

    pub(crate) fn session_pool_key(endpoint: &str, tab_id: &str) -> String {
        format!("{endpoint}\0{tab_id}")
    }

    pub(crate) fn network_broadcaster_for(
        &self,
        key: &str,
    ) -> tokio::sync::broadcast::Sender<crate::browser::cdp::NetworkResponseEvent> {
        let mut map = self.network_broadcasters.lock();
        map.entry(key.to_string())
            .or_insert_with(|| tokio::sync::broadcast::channel(128).0)
            .clone()
    }

    pub(crate) fn subscribe_network_responses(
        &self,
        key: &str,
    ) -> tokio::sync::broadcast::Receiver<crate::browser::cdp::NetworkResponseEvent> {
        self.network_broadcaster_for(key).subscribe()
    }

    pub(crate) fn resolve_persisted_download_dir(
        &self,
        data_dir: &Path,
        tab_id: &str,
    ) -> Option<String> {
        if let Some(dir) = self.configured_download_dirs.read().get(tab_id).cloned() {
            return Some(dir);
        }
        let persisted = load_persisted_download_dirs(data_dir);
        persisted
            .tabs
            .get(tab_id)
            .cloned()
            .or(persisted.default_dir)
    }

    pub(crate) async fn remove_tab_sessions(&self, endpoint: &str, tab_id: &str) {
        self.configured_download_dirs.write().remove(tab_id);
        let key = Self::session_pool_key(endpoint, tab_id);
        let suffix = format!("\0{tab_id}");
        {
            let mut guard = self.sessions.lock().await;
            guard.remove(&key);
            guard.retain(|k, _| !k.ends_with(&suffix));
        }
        let mut locks = self.tab_locks.lock();
        locks.remove(&key);
        locks.retain(|k, _| !k.ends_with(&suffix));
        let mut bcast = self.network_broadcasters.lock();
        bcast.remove(&key);
        bcast.retain(|k, _| !k.ends_with(&suffix));
    }

    pub(crate) async fn with_tab_session<T, F>(
        &self,
        endpoint: &str,
        target: &CdpTargetInfo,
        data_dir: &Path,
        op: F,
    ) -> Result<T>
    where
        F: for<'a> FnMut(
            &'a mut CdpSession,
        ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
    {
        self.with_tab_session_opts(endpoint, target, data_dir, false, op)
            .await
    }

    async fn with_tab_session_opts<T, F>(
        &self,
        endpoint: &str,
        target: &CdpTargetInfo,
        data_dir: &Path,
        skip_codex_attach: bool,
        mut op: F,
    ) -> Result<T>
    where
        F: for<'a> FnMut(
            &'a mut CdpSession,
        ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
    {
        let key = Self::session_pool_key(endpoint, &target.id);
        let tab_lock = self.tab_lock_for(&key);
        let _tab_guard = tab_lock.lock().await;
        let cached = {
            let mut guard = self.sessions.lock().await;
            let now = Instant::now();
            guard.retain(|_, entry| now.duration_since(entry.last_used) < SESSION_IDLE_TTL);
            guard.remove(&key).map(|entry| entry.session)
        };

        let (mut session, was_cached) = match cached {
            Some(s) => (s, true),
            None => (
                self.connect_tab_with_options(target, data_dir, skip_codex_attach, false)
                    .await?,
                false,
            ),
        };
        session
            .events
            .set_network_broadcaster(self.network_broadcaster_for(&key));

        match op(&mut session).await {
            Ok(val) => {
                if !session.is_broken() {
                    self.sessions.lock().await.insert(
                        key,
                        PooledSession {
                            session,
                            last_used: Instant::now(),
                        },
                    );
                }
                Ok(val)
            }
            Err(err) => {
                if session.is_broken() {
                    if was_cached || session.is_extension_transport() {
                        debug!(tab_id = %target.id, "CDP session broken; reconnecting once");
                        let mut fresh = self
                            .connect_tab_with_options(target, data_dir, false, true)
                            .await?;
                        fresh
                            .events
                            .set_network_broadcaster(self.network_broadcaster_for(&key));
                        let retry = op(&mut fresh).await;
                        if !fresh.is_broken() {
                            self.sessions.lock().await.insert(
                                key,
                                PooledSession {
                                    session: fresh,
                                    last_used: Instant::now(),
                                },
                            );
                        }
                        return retry;
                    }
                    return Err(err);
                }
                self.sessions.lock().await.insert(
                    key,
                    PooledSession {
                        session,
                        last_used: Instant::now(),
                    },
                );
                Err(err)
            }
        }
    }

    pub async fn status(&self, config: &AutomationConfig, data_dir: &Path) -> BrowserStatusReport {
        self.status_for_endpoint(config, data_dir, None).await
    }

    pub async fn status_for_endpoint(
        &self,
        config: &AutomationConfig,
        data_dir: &Path,
        endpoint_override: Option<&str>,
    ) -> BrowserStatusReport {
        let active_ports = discover_devtools_active_ports();
        self.status_with_active_ports(config, data_dir, endpoint_override, active_ports)
            .await
    }

    pub(crate) async fn status_with_active_ports(
        &self,
        config: &AutomationConfig,
        data_dir: &Path,
        endpoint_override: Option<&str>,
        active_ports: Vec<DevToolsActivePortInfo>,
    ) -> BrowserStatusReport {
        let mut endpoint = endpoint_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.trim_end_matches('/').to_string())
            .unwrap_or_else(|| {
                normalize_cdp_endpoint(
                    config.browser_use.cdp_endpoint.as_deref(),
                    config.browser_use.managed_cdp_port,
                )
            });
        let installed = detect_installed_browsers();
        let extension = probe_extension_bridge_status(data_dir).await;
        let codex_extension_detected =
            extension.codex_extension_installed || detect_codex_extension_host();

        let mut connected = false;
        let mut connection_mode = "disconnected".to_string();
        let mut browser_version = None;
        let mut user_agent = None;
        let mut open_tabs = 0usize;

        if endpoint_override.is_none()
            && config.browser_use.cdp_endpoint.is_none()
            && extension.bridge_connected
        {
            if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
                let label = match client.mode {
                    BridgeProtocolMode::Bifrost => "bifrost_extension",
                    BridgeProtocolMode::CodexCompat => "codex_extension",
                };
                endpoint = format!("{EXTENSION_ENDPOINT_PREFIX}{label}");
                connected = true;
                connection_mode = label.to_string();
                browser_version = Some(format!("Browser Extension ({label})"));
                open_tabs = client
                    .call("listTabs", json!({}))
                    .await
                    .map(|v| normalize_extension_tabs(&v).len())
                    .unwrap_or(0);
            }
        }

        if !connected && (endpoint.starts_with("ws://") || endpoint.starts_with("wss://")) {
            if let Ok(mut session) = CdpSession::connect(&endpoint).await {
                if let Ok((ver, ua)) = session.browser_version_info().await {
                    connected = true;
                    connection_mode = "devtools_active_port".to_string();
                    browser_version = Some(ver);
                    user_agent = (!ua.is_empty()).then_some(ua);
                    open_tabs = session
                        .list_page_targets(&endpoint)
                        .await
                        .map(|t| t.len())
                        .unwrap_or(0);
                }
            }
        } else if !connected {
            if let Ok(ver) = self.http.probe_version(&endpoint).await {
                connected = true;
                connection_mode = "http_cdp".to_string();
                browser_version = Some(ver.browser);
                user_agent = (!ver.user_agent.is_empty()).then_some(ver.user_agent);
                open_tabs = self
                    .http
                    .list_tabs(&endpoint)
                    .await
                    .map(|t| t.len())
                    .unwrap_or(0);
            } else if endpoint_override.is_none() && config.browser_use.cdp_endpoint.is_none() {
                for port_info in &active_ports {
                    if let Ok(ver) = self.http.probe_version(&port_info.http_endpoint).await {
                        endpoint = port_info.http_endpoint.clone();
                        connected = true;
                        connection_mode = "http_cdp".to_string();
                        browser_version = Some(ver.browser);
                        user_agent = (!ver.user_agent.is_empty()).then_some(ver.user_agent);
                        open_tabs = self
                            .http
                            .list_tabs(&endpoint)
                            .await
                            .map(|t| t.len())
                            .unwrap_or(0);
                        break;
                    }
                    if let Ok(mut session) = CdpSession::connect(&port_info.ws_url).await {
                        if let Ok((ver, ua)) = session.browser_version_info().await {
                            endpoint = port_info.ws_url.clone();
                            connected = true;
                            connection_mode = "devtools_active_port".to_string();
                            browser_version = Some(ver);
                            user_agent = (!ua.is_empty()).then_some(ua);
                            open_tabs = session
                                .list_page_targets(&endpoint)
                                .await
                                .map(|t| t.len())
                                .unwrap_or(0);
                            break;
                        }
                    }
                }
            }
        }

        let setup_guidance = if connected {
            format!("Connected via {connection_mode} ({endpoint}).")
        } else {
            extension.recommended_action.clone()
        };

        BrowserStatusReport {
            enabled: config.browser_use.enabled,
            endpoint,
            connected,
            connection_mode,
            browser_version,
            user_agent,
            open_tabs,
            installed_browsers: installed,
            devtools_active_ports: active_ports,
            codex_extension_detected,
            extension,
            setup_guidance,
            managed_profile_dir: config.managed_profile_dir(data_dir).display().to_string(),
        }
    }

    pub async fn launch_managed_browser(
        &self,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
        initial_url: Option<&str>,
    ) -> Result<Value> {
        self.launch_managed_browser_with_poll(
            config,
            data_dir,
            proxy_port,
            initial_url,
            30,
            Duration::from_millis(200),
        )
        .await
    }

    pub(crate) async fn launch_managed_browser_with_poll(
        &self,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
        initial_url: Option<&str>,
        max_attempts: usize,
        poll_interval: Duration,
    ) -> Result<Value> {
        let endpoint = normalize_cdp_endpoint(
            config.browser_use.cdp_endpoint.as_deref(),
            config.browser_use.managed_cdp_port,
        );
        if let Ok(ver) = self.http.probe_version(&endpoint).await {
            return Ok(json!({
                "already_running": true,
                "endpoint": endpoint,
                "browser": ver.browser,
            }));
        }

        if let Some(url) = initial_url {
            enforce_origin_policy(&config.browser_use, url)?;
        }

        let installed = detect_installed_browsers();
        let exe = select_browser_executable(&config.browser_use.preferred_browser, &installed)?;
        let profile_dir = config.managed_profile_dir(data_dir);
        std::fs::create_dir_all(&profile_dir)?;

        let effective_proxy = if config.browser_use.use_bifrost_proxy {
            proxy_port
        } else {
            None
        };
        let args = build_managed_launch_args(
            config.browser_use.managed_cdp_port,
            &profile_dir,
            effective_proxy,
            config.browser_use.headless,
            initial_url,
        );
        info!(executable = %exe.display(), port = config.browser_use.managed_cdp_port, "launching managed browser for CDP");

        let child = Command::new(&exe)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                AutomationError::BrowserCdp(format!(
                    "failed to launch browser '{}': {e}",
                    exe.display()
                ))
            })?;
        *self.managed_child.lock() = Some(child);

        for _ in 0..max_attempts {
            tokio::time::sleep(poll_interval).await;
            if let Ok(ver) = self.http.probe_version(&endpoint).await {
                return Ok(json!({
                    "already_running": false,
                    "endpoint": endpoint,
                    "browser": ver.browser,
                    "profile_dir": profile_dir.display().to_string(),
                }));
            }
        }

        self.terminate_managed_child();

        Err(AutomationError::BrowserCdp(format!(
            "managed browser launched but CDP endpoint {endpoint} did not become ready in time"
        )))
    }

    pub(crate) fn terminate_managed_child(&self) {
        if let Some(mut child) = self.managed_child.lock().take() {
            #[cfg(windows)]
            {
                let pid = child.id();
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    async fn resolve_endpoint(
        &self,
        op: &str,
        args: &Value,
        config: &AutomationConfig,
        data_dir: &Path,
    ) -> String {
        if let Some(ep) = args
            .get("endpoint")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
        {
            return ep;
        }
        let default_ep = normalize_cdp_endpoint(
            config.browser_use.cdp_endpoint.as_deref(),
            config.browser_use.managed_cdp_port,
        );
        if op == "launch" || config.browser_use.cdp_endpoint.is_some() {
            return default_ep;
        }
        if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
            if client.ping().await {
                let label = match client.mode {
                    BridgeProtocolMode::Bifrost => "bifrost_extension",
                    BridgeProtocolMode::CodexCompat => "codex_extension",
                };
                return format!("{EXTENSION_ENDPOINT_PREFIX}{label}");
            }
        }
        if self.http.probe_version(&default_ep).await.is_ok() {
            return default_ep;
        }
        let report = self.status_for_endpoint(config, data_dir, None).await;
        if report.connected {
            report.endpoint
        } else {
            default_ep
        }
    }

    pub async fn execute_command(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
    ) -> Result<Value> {
        Box::pin(self.execute_command_inner(op, args, scope, config, data_dir, proxy_port)).await
    }

    async fn execute_command_inner(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
    ) -> Result<Value> {
        let tier = browser_action_tier(op);
        enforce_scope(scope, tier, "browser_use", op)?;

        if op == "status" {
            let override_ep = args.get("endpoint").and_then(Value::as_str);
            let verbose = args
                .get("verbose")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let report = self
                .status_for_endpoint(config, data_dir, override_ep)
                .await;
            let mut claimed: Vec<String> = self.claims_for(&report.endpoint).into_iter().collect();
            claimed.sort();
            return cdp_observability::build_compact_browser_status(
                &report,
                &claimed,
                config.browser_use.headless,
                verbose,
            );
        }

        if !config.browser_use.enabled {
            return Err(AutomationError::PolicyDenied(
                "browser use is disabled on target device".to_string(),
            ));
        }

        #[cfg(any(target_os = "macos", test))]
        crate::computer::ComputerService::check_browser_abort(&self.abort_switch, data_dir).await?;
        #[cfg(not(any(target_os = "macos", test)))]
        self.abort_switch.check()?;

        match op {
            "profiles" => return Ok(json!({ "profiles": discover_browser_profiles() })),
            "history" if parse_history_scope(args)? == "browser" => {
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .filter(|&v| v > 0)
                    .unwrap_or(DEFAULT_HISTORY_LIMIT);
                let query = args.get("query").and_then(Value::as_str);
                let (entries, warnings) =
                    crate::browser::discovery::query_browser_history_with_warnings(query, limit);
                let mut out = json!({
                    "scope": "browser",
                    "browser_history": entries,
                });
                if !warnings.is_empty() {
                    out["warnings"] = json!(warnings);
                }
                return Ok(out);
            }
            "release_tab" => {
                let tab_id = args
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(
                            "release_tab requires non-empty 'tab_id'".to_string(),
                        )
                    })?;
                // A CLI client may release a tab by ID without repeating the
                // endpoint used to claim it. Never guess between two browsers.
                let mut claims = self.claimed_tabs.write();
                let endpoint = args["endpoint"]
                    .as_str()
                    .map(|s| s.trim().trim_end_matches('/'))
                    .filter(|s| !s.is_empty());
                let mut matching = claims
                    .keys()
                    .filter(|(ep, id)| id == tab_id && endpoint.is_none_or(|e| e == ep));
                let key = matching.next().cloned();
                if matching.next().is_some() {
                    return Err(AutomationError::InvalidArgument(
                        "tab claimed in multiple browsers; specify endpoint".into(),
                    ));
                }
                let was_claimed = key.is_some_and(|k| claims.remove(&k).is_some());
                return Ok(json!({
                    "tab_id": tab_id,
                    "claimed": false,
                    "was_claimed": was_claimed,
                }));
            }
            "batch" => {
                return Box::pin(self.exec_batch(args, scope, config, data_dir, proxy_port)).await;
            }
            _ => {}
        }

        let endpoint = Box::pin(self.resolve_endpoint(op, args, config, data_dir)).await;
        debug!(op = %op, endpoint = %endpoint, "executing browser use operation");

        match op {
            "claim_tab" => {
                let tab_id = args
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(
                            "claim_tab requires non-empty 'tab_id'".to_string(),
                        )
                    })?;
                let tabs = self.list_tabs_any(&endpoint, data_dir).await?;
                let matched_tab = tabs.into_iter().find(|t| t.id == tab_id).ok_or_else(|| {
                    AutomationError::NotFound(format!("tab '{tab_id}' not found"))
                })?;
                if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
                    if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
                        if client.mode == BridgeProtocolMode::CodexCompat && client.ping().await {
                            let numeric_id: i64 = tab_id.parse().map_err(|_| {
                                AutomationError::InvalidArgument(format!(
                                    "invalid extension tab_id '{tab_id}'"
                                ))
                            })?;
                            client
                                .call("claimUserTab", json!({ "tabId": numeric_id }))
                                .await?;
                        }
                    }
                }
                self.claimed_tabs
                    .write()
                    .entry((endpoint, tab_id.into()))
                    .or_insert(TabOrigin::User);
                Ok(json!({
                    "tab_id": tab_id,
                    "url": matched_tab.url,
                    "title": matched_tab.title,
                    "claimed": true,
                }))
            }
            "launch" => {
                let url = args.get("url").and_then(Value::as_str);
                Box::pin(self.launch_managed_browser(config, data_dir, proxy_port, url)).await
            }
            "tabs" => {
                let claimed_only = args
                    .get("claimed_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tabs = self.list_tabs_any(&endpoint, data_dir).await?;
                let claimed_set = self.claims_for(&endpoint);
                let annotated: Vec<Value> = tabs
                    .into_iter()
                    .filter(|t| !claimed_only || claimed_set.contains(&t.id))
                    .map(|t| {
                        let is_claimed = claimed_set.contains(&t.id);
                        let mut val = serde_json::to_value(&t).unwrap_or_else(|_| json!({}));
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("tab_id".to_string(), json!(t.id));
                            obj.insert("claimed".to_string(), json!(is_claimed));
                        }
                        val
                    })
                    .collect();
                Ok(json!({ "endpoint": endpoint, "tabs": annotated }))
            }
            "open_tab" => {
                let url = args
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("about:blank");
                let claim = args.get("claim").and_then(Value::as_bool).unwrap_or(true);
                enforce_origin_policy(&config.browser_use, url)?;
                let tab = self.open_tab_any(&endpoint, data_dir, url).await?;
                if claim && !tab.id.is_empty() {
                    self.claimed_tabs
                        .write()
                        .insert((endpoint, tab.id.clone()), TabOrigin::Temporary);
                }
                let tab_id = tab.id.clone();
                let mut val = serde_json::to_value(tab)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("tab_id".to_string(), json!(tab_id));
                    obj.insert("claimed".to_string(), json!(claim));
                }
                Ok(val)
            }
            "close_tab" => {
                let tab_id = args.get("tab_id").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("close_tab requires 'tab_id'".to_string())
                })?;
                let closed = self.close_tab_any(&endpoint, data_dir, tab_id).await?;
                self.claimed_tabs
                    .write()
                    .remove(&(endpoint.clone(), tab_id.into()));
                self.tab_snapshots.write().remove(tab_id);
                remove_persisted_tab_download_dir(data_dir, tab_id);
                self.remove_tab_sessions(&endpoint, tab_id).await;
                Ok(closed)
            }
            "finalize_tabs" => Box::pin(self.exec_finalize_tabs(&endpoint, data_dir)).await,
            "state" => Box::pin(self.exec_state(&endpoint, data_dir, args, config)).await,
            "navigate" | "back" | "forward" | "reload" | "activate_tab" | "screenshot"
            | "extract_content" | "click" | "hover" | "drag" | "type_text" | "select_text"
            | "set_value" | "select_option" | "upload_file" | "press_key" | "scroll"
            | "handle_dialog" | "wait_for" | "wait_for_response" | "console" | "downloads"
            | "cookies" | "storage" | "set_viewport" | "print_pdf" | "history" | "eval" | "cdp" => {
                if op == "navigate" {
                    let url = args.get("url").and_then(Value::as_str).ok_or_else(|| {
                        AutomationError::InvalidArgument("navigate requires 'url'".to_string())
                    })?;
                    enforce_origin_policy(&config.browser_use, url)?;
                    enforce_origin_capability(&config.browser_use, url, op)?;
                }
                let target = self.select_tab(&endpoint, data_dir, args).await?;
                if op != "navigate" {
                    enforce_origin_policy(&config.browser_use, &target.url)?;
                    enforce_origin_capability(&config.browser_use, &target.url, op)?;
                }
                if op == "wait_for_response" {
                    return Box::pin(
                        self.exec_wait_for_response(&endpoint, &target, data_dir, args),
                    )
                    .await;
                }
                let indices = self.resolve_tab_indices(&target.id, args)?;
                let op_owned = op.to_string();
                let tab_id = target.id.clone();
                let mut args_owned = args.clone();
                let mut replay_download_dir: Option<String> = None;
                if op == "downloads" {
                    let explicit_dir = args_owned
                        .get("download_dir")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(cdp_content::normalize_download_dir_path);
                    if let Some(dir_str) = explicit_dir {
                        self.configured_download_dirs
                            .write()
                            .insert(tab_id.clone(), dir_str.clone());
                        save_persisted_download_dir(data_dir, &tab_id, &dir_str);
                        if let Some(obj) = args_owned.as_object_mut() {
                            obj.insert("download_dir".to_string(), json!(dir_str));
                        }
                    } else {
                        let cached = self
                            .resolve_persisted_download_dir(data_dir, &tab_id)
                            .or_else(|| {
                                config
                                    .browser_use
                                    .download_dir
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(cdp_content::normalize_download_dir_path)
                            });
                        if let Some(fallback_dir) = cached {
                            if let Some(obj) = args_owned.as_object_mut() {
                                obj.insert(
                                    "_fallback_download_dir".to_string(),
                                    json!(fallback_dir),
                                );
                            }
                        }
                    }
                } else {
                    replay_download_dir = self.resolve_persisted_download_dir(data_dir, &tab_id);
                }
                // For `handle_dialog` in CodexCompat mode, dispatch directly without redundant
                // `attach`/`claimUserTab` probes that trigger `executeScript` cleanup deadlocks.
                let skip_codex_attach = op == "handle_dialog";
                let res = Box::pin(self.with_tab_session_opts(
                    &endpoint,
                    &target,
                    data_dir,
                    skip_codex_attach,
                    |session| {
                        let op_s = op_owned.clone();
                        let tid = tab_id.clone();
                        let a = args_owned.clone();
                        let idx = indices.clone();
                        let replay_dir = replay_download_dir.clone();
                        Box::pin(async move {
                            if session.pending_dialog().is_some() && !matches!(
                                op_s.as_str(),
                                "handle_dialog" | "cdp" | "console" | "activate_tab" | "downloads" | "wait_for_response"
                            ) {
                                // The user may have dismissed it from the browser UI.
                                session.drain_events(Duration::from_millis(10)).await?;
                                if session.pending_dialog().is_some() {
                                    return Err(AutomationError::BrowserCdp(
                                        "JavaScript dialog pending; use handle_dialog first".into(),
                                    ));
                                }
                            }
                            if let Some(ref dir_str) = replay_dir {
                                if session.configured_download_dir.as_deref()
                                    != Some(dir_str.as_str())
                                {
                                    if let Err(err) = session.apply_download_behavior(dir_str).await
                                    {
                                        if session.is_broken() {
                                            return Err(err);
                                        }
                                        tracing::warn!(
                                            download_dir = %dir_str,
                                            error = %err,
                                            "failed to replay persisted browser download_dir before command"
                                        );
                                    }
                                }
                            }
                            dispatch_tab_command(session, &op_s, &tid, &a, &idx).await
                        })
                    },
                ))
                .await;
                if op == "handle_dialog" {
                    res.map_err(|err| annotate_codex_dialog_error("handle_dialog", err))
                } else {
                    res
                }
            }
            other => Err(AutomationError::InvalidArgument(format!(
                "unknown browser_use command '{other}'"
            ))),
        }
    }

    async fn exec_state(
        &self,
        endpoint: &str,
        data_dir: &Path,
        args: &Value,
        config: &AutomationConfig,
    ) -> Result<Value> {
        let target = self.select_tab(endpoint, data_dir, args).await?;
        enforce_origin_policy(&config.browser_use, &target.url)?;
        enforce_origin_capability(&config.browser_use, &target.url, "state")?;
        let disable_diff = args
            .get("disable_diff")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let include_screenshot = args
            .get("include_screenshot")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let opts = AxCaptureOptions {
            max_depth: args
                .get("max_depth")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(DEFAULT_AX_MAX_DEPTH),
            max_nodes: args
                .get("max_nodes")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(DEFAULT_AX_MAX_NODES),
            include_bounds: args
                .get("include_bounds")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };
        let title = target.title.clone();
        let url = target.url.clone();

        let (snapshot, screenshot, pending_dialog, console_error_count) = self
            .with_tab_session(endpoint, &target, data_dir, |session| {
                let t = title.clone();
                let u = url.clone();
                let o = opts.clone();
                Box::pin(async move {
                    let _ = session.drain_events(Duration::from_millis(15)).await;
                    // A modal blocks the renderer, including AX and screenshots.
                    if let Some(dialog) = session.pending_dialog().cloned() {
                        return Ok((
                            AxSnapshot::default(),
                            None,
                            Some(dialog),
                            session.console_error_count(),
                        ));
                    }
                    let snap = session
                        .capture_ax_snapshot_with_options(Some(t), Some(u), &o)
                        .await?;
                    let shot = if include_screenshot {
                        Some(session.capture_screenshot(false).await?)
                    } else {
                        None
                    };
                    let dlg = session.pending_dialog().cloned();
                    let err_cnt = session.console_error_count();
                    Ok((snap, shot, dlg, err_cnt))
                })
            })
            .await?;

        let (view_snapshot, ax_text, is_diff) = {
            let mut cache = self.tab_snapshots.write();
            let prev = cache.get(&target.id).cloned();
            // A modal prevents fresh AX capture. Keep the same page's tree
            // visible so incremental clients retain the correct diff baseline.
            let snapshot = if pending_dialog.is_some() {
                prev.as_ref()
                    .filter(|s| s.url.as_deref() == Some(&target.url))
                    .cloned()
                    .unwrap_or(snapshot)
            } else {
                cache.insert(target.id.clone(), snapshot.clone());
                snapshot
            };
            if let Some(q) = query.as_deref() {
                let filtered = snapshot.filter_query(q);
                let text = filtered.render_full();
                (filtered, text, false)
            } else {
                let (text, diffed) = if disable_diff || pending_dialog.is_some() {
                    (snapshot.render_full(), false)
                } else {
                    snapshot.render_diff(prev.as_ref())
                };
                (snapshot, text, diffed)
            }
        };

        let include_snapshot = args.get("include_snapshot").and_then(Value::as_bool);
        let emit_snapshot = include_snapshot.unwrap_or(false);
        let mut payload = json!({
            "tab_id": target.id,
            "title": target.title,
            "url": target.url,
            "ax_text": ax_text,
            "is_diff": is_diff,
            "element_count": view_snapshot.elements.len(),
            "focused_element": view_snapshot.focused_element,
            "pending_dialog": pending_dialog,
            "console_error_count": console_error_count,
        });
        if let Some(shot) = screenshot {
            payload["screenshot"] = serde_json::to_value(shot)?;
        }
        if view_snapshot.truncated {
            payload["truncated"] = json!(true);
            if let Some(ref reason) = view_snapshot.truncated_reason {
                payload["truncated_reason"] = json!(reason);
            }
            if let Some(omitted) = view_snapshot.omitted_nodes {
                payload["omitted_nodes"] = json!(omitted);
            }
            payload["hint"] = json!(
                "AX tree was truncated; pass --query, --max-depth, or --max-nodes to narrow scope."
            );
        }
        if let Some(bo) = view_snapshot.bounds_omitted {
            payload["bounds_omitted"] = json!(bo);
        }
        if !view_snapshot.skipped_frames.is_empty() {
            payload["skipped_frames"] = json!(view_snapshot.skipped_frames);
        }
        if emit_snapshot {
            payload["snapshot"] = serde_json::to_value(view_snapshot)?;
        }
        Ok(payload)
    }

    async fn list_tabs_any(&self, endpoint: &str, data_dir: &Path) -> Result<Vec<CdpTargetInfo>> {
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp(
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch` to start a managed browser."
                        .to_string(),
                )
            })?;
            let val = client.call("listTabs", json!({})).await?;
            let mut tabs = normalize_extension_tabs(&val);
            for t in &mut tabs {
                t.ws_debugger_url = Some(endpoint.to_string());
            }
            Ok(tabs)
        } else if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            let mut session = CdpSession::connect(endpoint).await?;
            session.list_page_targets(endpoint).await
        } else {
            self.http.list_tabs(endpoint).await
        }
    }

    async fn open_tab_any(
        &self,
        endpoint: &str,
        data_dir: &Path,
        url: &str,
    ) -> Result<CdpTargetInfo> {
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp(
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch` to start a managed browser."
                        .to_string(),
                )
            })?;
            let val = client.call("createTab", json!({ "url": url })).await?;
            let id = val
                .get("id")
                .or_else(|| val.get("tabId"))
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            let mut resolved_url = val
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or(url)
                .to_string();
            // OpenAI Codex extension's `createTab` always creates `about:blank` and ignores `url`.
            // Attach and navigate the new tab via CDP when a concrete non-blank URL was requested,
            // and cache the attached session so subsequent commands avoid redundant `attach` calls.
            if client.mode == BridgeProtocolMode::CodexCompat && !id.is_empty() {
                if let Ok(numeric_id) = id.parse::<i64>() {
                    if !url.is_empty() && url != "about:blank" {
                        client.ensure_codex_attached(numeric_id).await?;
                        let nav_params = json!({
                            "tabId": numeric_id,
                            "method": "Page.navigate",
                            "params": { "url": url },
                        });
                        let nav = match client.call("executeCdp", nav_params.clone()).await {
                            Ok(v) => v,
                            Err(err) if is_extension_session_broken_error(&err) => {
                                client.ensure_codex_attached(numeric_id).await?;
                                client.call("executeCdp", nav_params).await?
                            }
                            Err(err) => return Err(err),
                        };
                        if let Some(err_text) = nav
                            .get("errorText")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            return Err(AutomationError::BrowserCdp(format!(
                                "Page.navigate failed for '{url}': {err_text}"
                            )));
                        }
                        resolved_url = url.to_string();
                        let key = Self::session_pool_key(endpoint, &id);
                        self.sessions.lock().await.insert(
                            key,
                            PooledSession {
                                session: CdpSession::from_extension_bridge(client, numeric_id),
                                last_used: Instant::now(),
                            },
                        );
                    }
                } else if !url.is_empty() && url != "about:blank" {
                    return Err(AutomationError::InvalidArgument(format!(
                        "invalid extension tab_id '{id}'"
                    )));
                }
            }
            Ok(CdpTargetInfo {
                id,
                target_type: "page".to_string(),
                title: val
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                url: resolved_url,
                ws_debugger_url: Some(endpoint.to_string()),
            })
        } else if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            let mut session = CdpSession::connect(endpoint).await?;
            let target_id = session.create_page_target(url).await?;
            Ok(CdpTargetInfo {
                id: target_id,
                target_type: "page".to_string(),
                title: String::new(),
                url: url.to_string(),
                ws_debugger_url: Some(endpoint.to_string()),
            })
        } else {
            self.http.open_tab(endpoint, url).await
        }
    }

    pub(crate) async fn close_tab_any(
        &self,
        endpoint: &str,
        data_dir: &Path,
        tab_id: &str,
    ) -> Result<Value> {
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp(
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch` to start a managed browser."
                        .to_string(),
                )
            })?;
            let numeric_id: i64 = tab_id.parse().map_err(|_| {
                AutomationError::InvalidArgument(format!("invalid extension tab_id '{tab_id}'"))
            })?;
            if client.mode == BridgeProtocolMode::CodexCompat {
                return Self::close_codex_tab(&client, tab_id, numeric_id).await;
            }
            client
                .call("closeTab", json!({ "tabId": numeric_id }))
                .await
        } else if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            let mut session = CdpSession::connect(endpoint).await?;
            session.close_page_target(tab_id).await?;
            Ok(json!({ "closed": tab_id }))
        } else {
            self.http.close_tab(endpoint, tab_id).await
        }
    }

    async fn is_codex_tab_absent(client: &ExtensionBridgeClient, tab_id: &str) -> bool {
        if let Ok(tabs_val) = client.call("listTabs", json!({})).await {
            return !normalize_extension_tabs(&tabs_val)
                .iter()
                .any(|t| t.id == tab_id);
        }
        false
    }

    async fn close_codex_tab(
        client: &ExtensionBridgeClient,
        tab_id: &str,
        numeric_id: i64,
    ) -> Result<Value> {
        let normalize_ok = |val: Value| -> Value {
            if val.is_null() || val == json!({}) {
                json!({ "closed": tab_id })
            } else {
                val
            }
        };

        // 1. Try direct `Page.close` first without calling `attach` (avoids re-entering
        //    Codex extension `executeScript` cleanup on already-attached or dialog-blocked tabs).
        let first_err = match client
            .call("closeTab", json!({ "tabId": numeric_id }))
            .await
        {
            Ok(val) => return Ok(normalize_ok(val)),
            Err(err) => err,
        };

        if is_codex_close_race_error(&first_err) && Self::is_codex_tab_absent(client, tab_id).await
        {
            return Ok(json!({ "closed": tab_id }));
        }

        // 2. If the tab simply wasn't attached/owned yet, attach once and retry `closeTab`.
        let second_err = if is_codex_not_attached_error(&first_err) {
            client
                .ensure_codex_attached(numeric_id)
                .await
                .map_err(|e| annotate_codex_dialog_error("close_tab", e))?;
            match client
                .call("closeTab", json!({ "tabId": numeric_id }))
                .await
            {
                Ok(val) => return Ok(normalize_ok(val)),
                Err(err) => {
                    if is_codex_close_race_error(&err)
                        && Self::is_codex_tab_absent(client, tab_id).await
                    {
                        return Ok(json!({ "closed": tab_id }));
                    }
                    err
                }
            }
        } else {
            first_err
        };

        // 3. If `Page.close` failed because a modal JS dialog / beforeunload blocked the page,
        //    attempt a direct `Page.handleJavaScriptDialog(accept: false)` (without `attach`) and
        //    retry `Page.close` once.
        let lower = second_err.to_string().to_ascii_lowercase();
        let may_be_dialog_blocked = !lower.contains("permission denied")
            && !is_codex_dialog_cleanup_error(&second_err)
            && (lower.contains("dialog")
                || lower.contains("beforeunload")
                || lower.contains("timed out")
                || lower.contains("prompt"));
        if may_be_dialog_blocked {
            let dismiss_res = client
                .call(
                    "executeCdp",
                    json!({
                        "tabId": numeric_id,
                        "method": "Page.handleJavaScriptDialog",
                        "params": { "accept": false },
                    }),
                )
                .await;
            if dismiss_res.is_ok() {
                match client
                    .call("closeTab", json!({ "tabId": numeric_id }))
                    .await
                {
                    Ok(val) => return Ok(normalize_ok(val)),
                    Err(err)
                        if is_codex_close_race_error(&err)
                            && Self::is_codex_tab_absent(client, tab_id).await =>
                    {
                        return Ok(json!({ "closed": tab_id }));
                    }
                    Err(err) => return Err(annotate_codex_dialog_error("close_tab", err)),
                }
            }
        }

        Err(annotate_codex_dialog_error("close_tab", second_err))
    }

    async fn select_tab(
        &self,
        endpoint: &str,
        data_dir: &Path,
        args: &Value,
    ) -> Result<CdpTargetInfo> {
        let tabs = self.list_tabs_any(endpoint, data_dir).await?;
        if tabs.is_empty() {
            return Err(AutomationError::NotFound(format!(
                "no open page tabs found at CDP endpoint {endpoint}"
            )));
        }
        if let Some(tab_id) = args.get("tab_id").and_then(Value::as_str) {
            return tabs
                .into_iter()
                .find(|t| t.id == tab_id)
                .ok_or_else(|| AutomationError::NotFound(format!("tab '{tab_id}' not found")));
        }
        if let Some(url_match) = args.get("tab_url").and_then(Value::as_str) {
            return tabs
                .into_iter()
                .find(|t| t.url == url_match || t.url.contains(url_match))
                .ok_or_else(|| {
                    AutomationError::NotFound(format!("no tab matching url '{url_match}'"))
                });
        }
        Ok(tabs.into_iter().next().unwrap())
    }

    #[cfg(test)]
    async fn connect_tab(&self, target: &CdpTargetInfo, data_dir: &Path) -> Result<CdpSession> {
        self.connect_tab_with_options(target, data_dir, false, false)
            .await
    }

    async fn connect_tab_with_options(
        &self,
        target: &CdpTargetInfo,
        data_dir: &Path,
        skip_codex_attach: bool,
        force_attach: bool,
    ) -> Result<CdpSession> {
        let ws_url = target.ws_debugger_url.as_deref().ok_or_else(|| {
            AutomationError::BrowserCdp(format!("tab '{}' has no webSocketDebuggerUrl", target.id))
        })?;
        if ws_url.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp("extension bridge is not running".to_string())
            })?;
            let numeric_id: i64 = target.id.parse().map_err(|_| {
                AutomationError::InvalidArgument(format!(
                    "invalid extension tab_id '{}'",
                    target.id
                ))
            })?;
            if client.mode == BridgeProtocolMode::CodexCompat {
                let need_attach = if force_attach {
                    true
                } else if skip_codex_attach {
                    false
                } else {
                    !client.is_tab_attached(numeric_id).await
                };
                if need_attach {
                    client.ensure_codex_attached(numeric_id).await?;
                }
            }
            return Ok(CdpSession::from_extension_bridge(client, numeric_id));
        }
        let mut session = CdpSession::connect(ws_url).await?;
        if ws_url.contains("/devtools/browser/") {
            session.attach_to_target(&target.id).await?;
        }
        session.enable_default_domains().await?;
        Ok(session)
    }

    fn resolve_backend_node_ref(
        &self,
        tab_id: &str,
        element_index: usize,
    ) -> Result<ResolvedElementRef> {
        let cache = self.tab_snapshots.read();
        let snap = cache.get(tab_id).ok_or_else(|| {
            AutomationError::InvalidArgument(
                "no cached AX state for this tab; call 'state' before targeting element_index"
                    .to_string(),
            )
        })?;
        let el = snap.find_by_index(element_index).ok_or_else(|| {
            AutomationError::NotFound(format!(
                "element_index {element_index} not found in tab '{tab_id}' AX snapshot"
            ))
        })?;
        let raw_id = el.backend_id.as_deref().ok_or_else(|| {
            AutomationError::InvalidArgument(format!(
                "element_index {element_index} does not have a backendDOMNodeId"
            ))
        })?;
        let backend_node_id = raw_id.parse::<i64>().map_err(|_| {
            AutomationError::InvalidArgument(format!("invalid backendDOMNodeId '{raw_id}'"))
        })?;
        Ok(ResolvedElementRef {
            backend_node_id,
            frame_id: el.frame_id.clone(),
        })
    }

    fn resolve_tab_indices(&self, tab_id: &str, args: &Value) -> Result<ResolvedTabIndices> {
        let element = match args.get("element_index").and_then(Value::as_u64) {
            Some(idx) => Some(self.resolve_backend_node_ref(tab_id, idx as usize)?),
            None => None,
        };
        let from_element = match args.get("from_element_index").and_then(Value::as_u64) {
            Some(idx) => Some(self.resolve_backend_node_ref(tab_id, idx as usize)?),
            None => None,
        };
        let to_element = match args.get("to_element_index").and_then(Value::as_u64) {
            Some(idx) => Some(self.resolve_backend_node_ref(tab_id, idx as usize)?),
            None => None,
        };
        Ok(ResolvedTabIndices {
            element,
            from_element,
            to_element,
        })
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
