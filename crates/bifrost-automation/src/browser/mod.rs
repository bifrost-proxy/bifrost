pub mod cdp;
pub mod cdp_actions;
pub mod cdp_content;
pub mod cdp_extra;
pub mod discovery;
pub mod extension;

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
use std::path::Path;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, info};

use crate::ax::AxSnapshot;
use crate::browser::cdp::CdpSession;
use crate::browser::cdp_actions::{
    dispatch_tab_command, AxCaptureOptions, ResolvedTabIndices, DEFAULT_AX_MAX_DEPTH,
    DEFAULT_AX_MAX_NODES,
};
use crate::browser::cdp_extra::{ResolvedElementRef, DEFAULT_HISTORY_LIMIT};
use crate::browser::discovery::{
    build_managed_launch_args, detect_codex_extension_host, detect_installed_browsers,
    discover_browser_profiles, discover_devtools_active_ports, normalize_cdp_endpoint,
    parse_history_scope, query_browser_history, select_browser_executable, CdpHttpClient,
    CdpTargetInfo, DevToolsActivePortInfo, InstalledBrowser,
};
use crate::browser::extension::{
    is_codex_close_race_error, normalize_extension_tabs, probe_extension_bridge_status,
    BridgeProtocolMode, ExtensionBridgeClient, ExtensionBridgeStatus,
};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::policy::{
    browser_action_tier, enforce_origin_capability, enforce_origin_policy, enforce_scope,
    AbortSwitch, AutomationScope,
};

pub(crate) const EXTENSION_ENDPOINT_PREFIX: &str = "extension://";
const SESSION_IDLE_TTL: Duration = Duration::from_secs(120);

struct PooledSession {
    session: CdpSession,
    last_used: Instant,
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
    pub open_tabs: usize,
    pub installed_browsers: Vec<InstalledBrowser>,
    pub devtools_active_ports: Vec<DevToolsActivePortInfo>,
    pub codex_extension_detected: bool,
    pub extension: ExtensionBridgeStatus,
    pub setup_guidance: String,
    pub managed_profile_dir: String,
}

pub struct BrowserService {
    http: CdpHttpClient,
    abort_switch: AbortSwitch,
    managed_child: Mutex<Option<Child>>,
    pub(crate) tab_snapshots: RwLock<HashMap<String, AxSnapshot>>,
    pub(crate) claimed_tabs: RwLock<HashSet<String>>,
    sessions: tokio::sync::Mutex<HashMap<String, PooledSession>>,
}

impl BrowserService {
    pub fn new(abort_switch: AbortSwitch) -> Self {
        Self {
            http: CdpHttpClient::new(),
            abort_switch,
            managed_child: Mutex::new(None),
            tab_snapshots: RwLock::new(HashMap::new()),
            claimed_tabs: RwLock::new(HashSet::new()),
            sessions: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn has_persistent_state(&self) -> bool {
        !self.tab_snapshots.read().is_empty() || !self.claimed_tabs.read().is_empty()
    }

    fn session_pool_key(endpoint: &str, tab_id: &str) -> String {
        format!("{endpoint}\0{tab_id}")
    }

    pub(crate) async fn remove_tab_sessions(&self, endpoint: &str, tab_id: &str) {
        let key = Self::session_pool_key(endpoint, tab_id);
        let suffix = format!("\0{tab_id}");
        let mut guard = self.sessions.lock().await;
        guard.remove(&key);
        guard.retain(|k, _| !k.ends_with(&suffix));
    }

    async fn with_tab_session<T, F>(
        &self,
        endpoint: &str,
        target: &CdpTargetInfo,
        data_dir: &Path,
        mut op: F,
    ) -> Result<T>
    where
        F: for<'a> FnMut(
            &'a mut CdpSession,
        ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
    {
        let key = Self::session_pool_key(endpoint, &target.id);
        let cached = {
            let mut guard = self.sessions.lock().await;
            let now = Instant::now();
            guard.retain(|_, entry| now.duration_since(entry.last_used) < SESSION_IDLE_TTL);
            guard.remove(&key).map(|entry| entry.session)
        };

        let (mut session, was_cached) = match cached {
            Some(s) => (s, true),
            None => (self.connect_tab(target, data_dir).await?, false),
        };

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
                    if was_cached {
                        debug!(tab_id = %target.id, "pooled CDP session broken; reconnecting once");
                        let mut fresh = self.connect_tab(target, data_dir).await?;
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
                if let Ok(ver) = session.browser_version().await {
                    connected = true;
                    connection_mode = "devtools_active_port".to_string();
                    browser_version = Some(ver);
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
                        open_tabs = self
                            .http
                            .list_tabs(&endpoint)
                            .await
                            .map(|t| t.len())
                            .unwrap_or(0);
                        break;
                    }
                    if let Ok(mut session) = CdpSession::connect(&port_info.ws_url).await {
                        if let Ok(ver) = session.browser_version().await {
                            endpoint = port_info.ws_url.clone();
                            connected = true;
                            connection_mode = "devtools_active_port".to_string();
                            browser_version = Some(ver);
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

        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Ok(ver) = self.http.probe_version(&endpoint).await {
                return Ok(json!({
                    "already_running": false,
                    "endpoint": endpoint,
                    "browser": ver.browser,
                    "profile_dir": profile_dir.display().to_string(),
                }));
            }
        }

        Err(AutomationError::BrowserCdp(format!(
            "managed browser launched but CDP endpoint {endpoint} did not become ready in time"
        )))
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
            return Ok(serde_json::to_value(
                self.status_for_endpoint(config, data_dir, override_ep)
                    .await,
            )?);
        }

        if !config.browser_use.enabled {
            return Err(AutomationError::PolicyDenied(
                "browser use is disabled on target device".to_string(),
            ));
        }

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
                return Ok(json!({
                    "scope": "browser",
                    "browser_history": query_browser_history(query, limit),
                }));
            }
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
                let use_extension = args
                    .get("endpoint")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().starts_with(EXTENSION_ENDPOINT_PREFIX))
                    .unwrap_or_else(|| config.browser_use.cdp_endpoint.is_none());
                if use_extension {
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
                self.claimed_tabs.write().insert(tab_id.to_string());
                return Ok(json!({ "tab_id": tab_id, "claimed": true }));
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
                let was_claimed = self.claimed_tabs.write().remove(tab_id);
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
                let claimed_set = self.claimed_tabs.read().clone();
                let annotated: Vec<Value> = tabs
                    .into_iter()
                    .filter(|t| !claimed_only || claimed_set.contains(&t.id))
                    .map(|t| {
                        let is_claimed = claimed_set.contains(&t.id);
                        let mut val = serde_json::to_value(&t).unwrap_or_else(|_| json!({}));
                        if let Some(obj) = val.as_object_mut() {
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
                    self.claimed_tabs.write().insert(tab.id.clone());
                }
                let mut val = serde_json::to_value(tab)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("claimed".to_string(), json!(claim));
                }
                Ok(val)
            }
            "close_tab" => {
                let tab_id = args.get("tab_id").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("close_tab requires 'tab_id'".to_string())
                })?;
                self.claimed_tabs.write().remove(tab_id);
                self.tab_snapshots.write().remove(tab_id);
                self.remove_tab_sessions(&endpoint, tab_id).await;
                self.close_tab_any(&endpoint, data_dir, tab_id).await
            }
            "finalize_tabs" => Box::pin(self.exec_finalize_tabs(&endpoint, data_dir)).await,
            "state" => Box::pin(self.exec_state(&endpoint, data_dir, args, config)).await,
            "navigate" | "back" | "forward" | "reload" | "activate_tab" | "screenshot"
            | "extract_content" | "click" | "hover" | "drag" | "type_text" | "set_value"
            | "select_option" | "upload_file" | "press_key" | "scroll" | "handle_dialog"
            | "wait_for" | "wait_for_response" | "console" | "downloads" | "cookies"
            | "storage" | "set_viewport" | "print_pdf" | "history" | "eval" | "cdp" => {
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
                let indices = self.resolve_tab_indices(&target.id, args)?;
                let op_owned = op.to_string();
                let tab_id = target.id.clone();
                let mut args_owned = args.clone();
                if op == "downloads" {
                    let has_explicit = args_owned
                        .get("download_dir")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty());
                    if !has_explicit {
                        if let Some(default_dir) = config
                            .browser_use
                            .download_dir
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            if let Some(obj) = args_owned.as_object_mut() {
                                obj.insert("download_dir".to_string(), json!(default_dir));
                            }
                        }
                    }
                }
                Box::pin(
                    self.with_tab_session(&endpoint, &target, data_dir, |session| {
                        let op_s = op_owned.clone();
                        let tid = tab_id.clone();
                        let a = args_owned.clone();
                        let idx = indices.clone();
                        Box::pin(async move {
                            dispatch_tab_command(session, &op_s, &tid, &a, &idx).await
                        })
                    }),
                )
                .await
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
            cache.insert(target.id.clone(), snapshot.clone());
            if let Some(q) = query.as_deref() {
                let filtered = snapshot.filter_query(q);
                let text = filtered.render_full();
                (filtered, text, false)
            } else {
                let (text, diffed) = if disable_diff {
                    (snapshot.render_full(), false)
                } else {
                    snapshot.render_diff(prev.as_ref())
                };
                (snapshot, text, diffed)
            }
        };

        Ok(json!({
            "tab_id": target.id,
            "title": target.title,
            "url": target.url,
            "ax_text": ax_text,
            "is_diff": is_diff,
            "element_count": view_snapshot.elements.len(),
            "focused_element": view_snapshot.focused_element,
            "pending_dialog": pending_dialog,
            "console_error_count": console_error_count,
            "snapshot": view_snapshot,
            "screenshot": screenshot,
        }))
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
            // Attach and navigate the new tab via CDP when a concrete non-blank URL was requested.
            if client.mode == BridgeProtocolMode::CodexCompat
                && !url.is_empty()
                && url != "about:blank"
                && !id.is_empty()
            {
                let numeric_id: i64 = id.parse().map_err(|_| {
                    AutomationError::InvalidArgument(format!("invalid extension tab_id '{id}'"))
                })?;
                client.ensure_codex_attached(numeric_id).await?;
                let nav = client
                    .call(
                        "executeCdp",
                        json!({
                            "tabId": numeric_id,
                            "method": "Page.navigate",
                            "params": { "url": url },
                        }),
                    )
                    .await?;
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
                client.ensure_codex_attached(numeric_id).await?;
                return match client
                    .call("closeTab", json!({ "tabId": numeric_id }))
                    .await
                {
                    Ok(val) if val.is_null() || val == json!({}) => Ok(json!({ "closed": tab_id })),
                    Ok(val) => Ok(val),
                    Err(err) if is_codex_close_race_error(&err) => {
                        if let Ok(tabs_val) = client.call("listTabs", json!({})).await {
                            if !normalize_extension_tabs(&tabs_val)
                                .iter()
                                .any(|t| t.id == tab_id)
                            {
                                return Ok(json!({ "closed": tab_id }));
                            }
                        }
                        Err(err)
                    }
                    Err(err) => Err(err),
                };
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

    async fn connect_tab(&self, target: &CdpTargetInfo, data_dir: &Path) -> Result<CdpSession> {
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
            client.ensure_codex_attached(numeric_id).await?;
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
mod tests {
    use super::*;
    use base64::Engine as _;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    fn sample_png_base64(width: u32, height: u32) -> String {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        base64::engine::general_purpose::STANDARD.encode(&png)
    }

    struct MockCdpState {
        ws_connections: AtomicUsize,
        wait_selector_polls: AtomicUsize,
        wait_text_polls: AtomicUsize,
        drop_next_ws: AtomicUsize,
        recorded_methods: parking_lot::Mutex<Vec<String>>,
    }

    async fn spawn_mock_cdp_server() -> (String, Arc<MockCdpState>, tokio::task::JoinHandle<()>) {
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_url = format!("ws://127.0.0.1:{}/devtools/page/tab-1", ws_addr.port());
        let state = Arc::new(MockCdpState {
            ws_connections: AtomicUsize::new(0),
            wait_selector_polls: AtomicUsize::new(0),
            wait_text_polls: AtomicUsize::new(0),
            drop_next_ws: AtomicUsize::new(0),
            recorded_methods: parking_lot::Mutex::new(Vec::new()),
        });
        let ws_state = Arc::clone(&state);
        let png_b64 = sample_png_base64(800, 600);

        tokio::spawn(async move {
            while let Ok((stream, _)) = ws_listener.accept().await {
                let st = Arc::clone(&ws_state);
                let png = png_b64.clone();
                tokio::spawn(async move {
                    st.ws_connections.fetch_add(1, Ordering::SeqCst);
                    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                    while let Some(Ok(Message::Text(txt))) = ws.next().await {
                        let req: Value = serde_json::from_str(&txt).unwrap();
                        let id = req["id"].as_u64().unwrap();
                        let method = req["method"].as_str().unwrap();
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        st.recorded_methods.lock().push(method.to_string());

                        if st.drop_next_ws.load(Ordering::SeqCst) > 0
                            && method == "Runtime.evaluate"
                        {
                            st.drop_next_ws.fetch_sub(1, Ordering::SeqCst);
                            let _ = ws.send(Message::Close(None)).await;
                            break;
                        }

                        if method == "Page.navigate" {
                            for ev in [
                                json!({
                                    "method": "Runtime.consoleAPICalled",
                                    "params": { "type": "error", "args": [{ "value": "nav error" }], "timestamp": 1700000000000.0 }
                                }),
                                json!({
                                    "method": "Browser.downloadWillBegin",
                                    "params": { "guid": "g-1", "url": "https://example.com/report.csv", "suggestedFilename": "report.csv" }
                                }),
                                json!({
                                    "method": "Browser.downloadProgress",
                                    "params": { "guid": "g-1", "state": "completed" }
                                }),
                                json!({ "method": "Page.loadEventFired", "params": {} }),
                            ] {
                                let _ = ws.send(Message::Text(ev.to_string().into())).await;
                            }
                        } else if method == "Page.reload" {
                            let dlg_ev = json!({
                                "method": "Page.javascriptDialogOpening",
                                "params": { "type": "confirm", "message": "Leave page?", "url": "https://example.com/demo" }
                            });
                            let _ = ws.send(Message::Text(dlg_ev.to_string().into())).await;
                        }

                        let result = match method {
                            "Accessibility.getFullAXTree" => {
                                if params.get("frameId").and_then(Value::as_str) == Some("iframe-1")
                                {
                                    json!({
                                        "nodes": [{
                                            "nodeId": "f-1",
                                            "backendDOMNodeId": 201,
                                            "role": { "value": "button" },
                                            "name": { "value": "Iframe Submit" }
                                        }]
                                    })
                                } else {
                                    json!({
                                        "nodes": [
                                            { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Mock Page" }, "childIds": ["2", "3"] },
                                            {
                                                "nodeId": "2",
                                                "backendDOMNodeId": 77,
                                                "role": { "value": "textbox" },
                                                "name": { "value": "Query" },
                                                "properties": [
                                                    { "name": "focused", "value": { "value": true } },
                                                    { "name": "placeholder", "value": { "value": "Type here" } }
                                                ]
                                            },
                                            {
                                                "nodeId": "3",
                                                "backendDOMNodeId": 88,
                                                "role": { "value": "combobox" },
                                                "name": { "value": "Country" },
                                                "properties": [{ "name": "expanded", "value": { "value": false } }]
                                            }
                                        ]
                                    })
                                }
                            }
                            "Page.getFrameTree" => json!({
                                "frameTree": {
                                    "frame": { "id": "main-frame" },
                                    "childFrames": [{ "frame": { "id": "iframe-1" } }]
                                }
                            }),
                            "Page.captureScreenshot" => json!({ "data": png }),
                            "DOM.getBoxModel" => json!({
                                "model": {
                                    "content": [10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0],
                                    "border": [10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0]
                                }
                            }),
                            "DOM.resolveNode" => json!({ "object": { "objectId": "obj-77" } }),
                            "Runtime.callFunctionOn" => {
                                let fn_decl = params
                                    .get("functionDeclaration")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if fn_decl.contains("selected_value") {
                                    json!({ "result": { "value": { "selected_value": "us", "selected_label": "United States", "selected_index": 1 } } })
                                } else {
                                    json!({ "result": { "value": { "kind": "input", "value": "hello" } } })
                                }
                            }
                            "Runtime.evaluate" => {
                                let expr = params
                                    .get("expression")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let by_val = params
                                    .get("returnByValue")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true);
                                if !by_val {
                                    if expr.contains("#missing") {
                                        json!({ "result": { "type": "object", "subtype": "null", "value": null } })
                                    } else {
                                        json!({ "result": { "type": "object", "objectId": "obj-sel-1" } })
                                    }
                                } else if expr == "document.readyState" {
                                    json!({ "result": { "value": "complete" } })
                                } else if expr.contains("getBoundingClientRect")
                                    && expr.contains("scrollIntoView")
                                {
                                    if expr.contains("#missing") {
                                        json!({ "result": { "value": null } })
                                    } else {
                                        json!({ "result": { "value": { "x": 150.0, "y": 250.0, "width": 80.0, "height": 30.0 } } })
                                    }
                                } else if expr.contains("getComputedStyle") {
                                    if expr.contains("#never") {
                                        json!({ "result": { "value": { "found": false, "visible": false } } })
                                    } else {
                                        let found =
                                            st.wait_selector_polls.fetch_add(1, Ordering::SeqCst)
                                                >= 1;
                                        json!({ "result": { "value": { "found": found, "visible": found } } })
                                    }
                                } else if expr.contains("innerText") {
                                    let found =
                                        st.wait_text_polls.fetch_add(1, Ordering::SeqCst) >= 1;
                                    json!({ "result": { "value": found } })
                                } else if expr.contains("performance.getEntriesByType") {
                                    json!({ "result": { "value": { "ready": true, "count": 3 } } })
                                } else {
                                    json!({ "result": { "value": 42 } })
                                }
                            }
                            "Page.navigate" => json!({ "frameId": "f1", "loaderId": "l1" }),
                            _ => json!({}),
                        };
                        let _ = ws
                            .send(Message::Text(
                                json!({ "id": id, "result": result }).to_string().into(),
                            ))
                            .await;
                    }
                });
            }
        });

        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = http_listener.accept().await {
                let ws_url = ws_url.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");
                    let body = if path.starts_with("/json/version") {
                        json!({ "Browser": "MockChrome/130.0", "Protocol-Version": "1.3", "webSocketDebuggerUrl": ws_url }).to_string()
                    } else if path.starts_with("/json/list") {
                        json!([{ "id": "tab-1", "type": "page", "title": "Mock Page", "url": "https://example.com/demo", "webSocketDebuggerUrl": ws_url }]).to_string()
                    } else if path.starts_with("/json/new") {
                        json!({ "id": "tab-2", "type": "page", "title": "New Tab", "url": "https://example.com/new", "webSocketDebuggerUrl": ws_url }).to_string()
                    } else {
                        "Target is closing".to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        (
            format!("http://127.0.0.1:{}", http_addr.port()),
            state,
            handle,
        )
    }

    #[tokio::test]
    async fn browser_service_pooled_sessions_events_and_all_bua_commands() {
        let (endpoint, mock_state, _handle) = spawn_mock_cdp_server().await;
        let dir = tempdir().unwrap();
        let mut cfg = AutomationConfig::default();
        cfg.browser_use.cdp_endpoint = Some(endpoint.clone());
        let service = BrowserService::new(AbortSwitch::new());
        let obs = |op: &'static str, args: Value| {
            let (svc, c, p) = (&service, &cfg, dir.path());
            async move {
                svc.execute_command(op, &args, AutomationScope::Observe, c, p, None)
                    .await
            }
        };
        let ctl = |op: &'static str, args: Value| {
            let (svc, c, p) = (&service, &cfg, dir.path());
            async move {
                svc.execute_command(op, &args, AutomationScope::Control, c, p, None)
                    .await
            }
        };

        let status = obs("status", json!({})).await.unwrap();
        assert_eq!(status["connected"], true);
        let tabs = obs("tabs", json!({})).await.unwrap();
        assert_eq!(tabs["tabs"][0]["id"], "tab-1");

        let state = obs("state", json!({"include_screenshot": true}))
            .await
            .unwrap();
        assert_eq!(state["is_diff"], false);
        assert_eq!(state["element_count"], 4);
        assert_eq!(state["focused_element"], 2);
        assert_eq!(state["snapshot"]["elements"][1]["placeholder"], "Type here");
        assert!(state["snapshot"]["elements"][1]["bounds"].is_object());
        assert_eq!(state["snapshot"]["elements"][3]["frame_id"], "iframe-1");
        assert_eq!(state["screenshot"]["width"], 800);
        assert_eq!(state["screenshot"]["height"], 600);

        let queried = obs("state", json!({"query": "iframe submit"}))
            .await
            .unwrap();
        assert_eq!(queried["element_count"], 1);
        assert_eq!(queried["snapshot"]["elements"][0]["index"], 4);

        let nav = ctl(
            "navigate",
            json!({"url": "https://example.com/p2", "wait_until": "load"}),
        )
        .await
        .unwrap();
        assert_eq!(nav["result"]["loaded"], true);
        assert_eq!(nav["result"]["frameId"], "f1");
        assert_eq!(nav["result"]["console_error_count"], 1);

        let nav_none = ctl(
            "navigate",
            json!({"url": "https://example.com/p3", "wait_until": "none"}),
        )
        .await
        .unwrap();
        assert_eq!(nav_none["result"]["loaded"], false);

        let con = obs("console", json!({"level": "error", "clear": true}))
            .await
            .unwrap();
        assert_eq!(con["messages"].as_array().unwrap().len(), 2);
        assert_eq!(con["messages"][0]["text"], "nav error");
        assert_eq!(con["downloads"][0]["state"], "completed");

        ctl("cdp", json!({"method": "Page.reload", "params": {}}))
            .await
            .unwrap();
        let state_dlg = obs("state", json!({})).await.unwrap();
        assert_eq!(state_dlg["pending_dialog"]["dialog_type"], "confirm");

        let dlg_res = ctl("handle_dialog", json!({"accept": true})).await.unwrap();
        assert_eq!(dlg_res["accepted"], true);
        assert_eq!(dlg_res["dialog"]["dialog_type"], "confirm");

        // All commands so far reused 1 persistent WebSocket session!
        assert_eq!(mock_state.ws_connections.load(Ordering::SeqCst), 1);

        // Simulate abrupt WS close -> auto-retry reconnects seamlessly once.
        mock_state.drop_next_ws.store(1, Ordering::SeqCst);
        let eval = ctl("eval", json!({"expression": "21 * 2"})).await.unwrap();
        assert_eq!(eval["result"], 42);
        assert_eq!(mock_state.ws_connections.load(Ordering::SeqCst), 2);

        // Idle TTL eviction: backdate last_used -> next command opens a fresh WS session.
        {
            let mut guard = service.sessions.lock().await;
            for entry in guard.values_mut() {
                entry.last_used = Instant::now() - SESSION_IDLE_TTL - Duration::from_secs(1);
            }
        }
        ctl("eval", json!({"expression": "1 + 1"})).await.unwrap();
        assert_eq!(mock_state.ws_connections.load(Ordering::SeqCst), 3);

        // Interactive actions: click, hover, drag, type_text, set_value, select_option, upload_file, press_key, scroll
        let clicked = ctl("click", json!({"element_index": 2})).await.unwrap();
        assert_eq!(clicked["clicked"]["x"], 60.0);
        let sel_click = ctl("click", json!({"selector": "#submit"})).await.unwrap();
        assert_eq!(sel_click["clicked"]["x"], 150.0);
        let hovered = ctl("hover", json!({"selector": "#menu"})).await.unwrap();
        assert_eq!(hovered["hovered"]["x"], 150.0);
        let dragged = ctl(
            "drag",
            json!({"from_element_index": 2, "to_selector": "#drop", "steps": 4, "duration_ms": 0}),
        )
        .await
        .unwrap();
        assert_eq!(dragged["dragged"]["from_x"], 60.0);
        assert_eq!(dragged["dragged"]["to_x"], 150.0);

        ctl("type_text", json!({"selector": "#input", "text": "hi"}))
            .await
            .unwrap();
        let sv = ctl("set_value", json!({"selector": "#input", "value": "hello"}))
            .await
            .unwrap();
        assert_eq!(sv["detail"]["kind"], "input");
        let sel_opt = ctl("select_option", json!({"element_index": 3, "value": "us"}))
            .await
            .unwrap();
        assert_eq!(sel_opt["selected_value"], "us");
        let uploaded = ctl(
            "upload_file",
            json!({"selector": "input[type=file]", "files": ["/tmp/a.txt"]}),
        )
        .await
        .unwrap();
        assert_eq!(uploaded["uploaded_count"], 1);
        ctl("press_key", json!({"element_index": 2, "key": "Return"}))
            .await
            .unwrap();
        ctl("scroll", json!({"direction": "down", "amount": 200}))
            .await
            .unwrap();

        // wait_for selector + text + network_idle, and timeout error path
        let wf = ctl(
            "wait_for",
            json!({"selector": ".ready", "text": "Loaded", "network_idle": true, "timeout_ms": 2000, "interval_ms": 20}),
        )
        .await
        .unwrap();
        assert_eq!(wf["matched"], true);
        assert!(ctl(
            "wait_for",
            json!({"selector": "#never", "timeout_ms": 100, "interval_ms": 20})
        )
        .await
        .is_err());

        // open_tab & close_tab evicts pooled session
        let opened = ctl("open_tab", json!({"url": "https://example.com/new"}))
            .await
            .unwrap();
        assert_eq!(opened["id"], "tab-2");
        ctl("close_tab", json!({"tab_id": "tab-1"})).await.unwrap();
        assert!(service.sessions.lock().await.is_empty());

        for op in [
            "hover",
            "drag",
            "select_option",
            "upload_file",
            "handle_dialog",
            "wait_for",
        ] {
            assert!(
                obs(op, json!({})).await.is_err(),
                "Observe scope must reject {op}"
            );
        }
        for (op, payload) in [
            ("set_value", json!({"value": "x"})),
            ("set_value", json!({"selector": "#missing", "value": "x"})),
            ("select_option", json!({"selector": "select"})),
            ("upload_file", json!({"selector": "input", "files": []})),
            ("wait_for", json!({})),
            ("click", json!({"selector": "#missing"})),
            ("bogus", json!({})),
        ] {
            assert!(
                ctl(op, payload.clone()).await.is_err(),
                "expected error for {op} {payload}"
            );
        }
    }
}
