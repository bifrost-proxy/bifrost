mod args;
pub mod cdp;
pub mod cdp_actions;
pub(crate) mod cdp_ax;
pub mod cdp_content;
pub mod cdp_devtools;
pub(crate) mod cdp_dom;
pub(crate) mod cdp_events;
pub mod cdp_extra;
pub(crate) mod cdp_forms;
pub(crate) mod cdp_input;
pub(crate) mod cdp_observability;
pub(crate) mod cdp_oopif;
pub(crate) mod cdp_screenshot;
pub(crate) mod cdp_shadow;
mod commands;
pub mod discovery;
pub(crate) mod download_state;
pub mod extension;
pub(crate) mod extension_host;
pub mod extension_launcher;
pub(crate) mod proxy_trust;
pub mod recovery;
mod tabs;

pub(crate) use args::{
    apply_cached_browser_coordinate_space, apply_document_scroll_offset,
    is_crash_recovery_operation, normalize_browser_args,
};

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
mod hardening_tests;
#[cfg(test)]
mod p2_polish_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod service_tests;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Child;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::debug;

use crate::ax::AxSnapshot;
use crate::browser::cdp::CdpSession;
use crate::browser::discovery::{
    detect_codex_extension_host, detect_installed_browsers, discover_devtools_active_ports,
    normalize_cdp_endpoint, CdpHttpClient, CdpTargetInfo, DevToolsActivePortInfo, InstalledBrowser,
};
use crate::browser::extension::{
    default_native_host_registry, native_messaging_host_dirs, normalize_extension_tabs,
    probe_extension_bridge_status_with_dirs_and_registry, BridgeProtocolMode,
    ExtensionBridgeClient, ExtensionBridgeStatus, NativeHostRegistry,
};
use crate::browser::recovery::{
    attempt_codex_compat_auto_recovery, build_browser_not_connected_error,
    build_disconnected_guidance, BrowserAutoRecoveryReport, BrowserRecoveryAction,
    AUTO_CONNECT_POLL_INTERVAL, DEFAULT_AUTO_CONNECT_WAIT_BUDGET,
};
use crate::config::{AutomationConfig, AutomationError, Result};
#[cfg(test)]
use crate::policy::AutomationScope;
use crate::policy::{AbortSwitch, ActionRateLimiter};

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_recovery: Option<BrowserAutoRecoveryReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recommended_actions: Vec<BrowserRecoveryAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
    pub managed_profile_dir: String,
}

#[cfg(test)]
pub(crate) use crate::browser::download_state::{
    download_dir_state_path, load_persisted_download_dirs,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabOrigin {
    User,
    Temporary,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TabLease {
    pub(crate) origin: TabOrigin,
    pub(crate) session_id: String,
}

pub(crate) fn extract_caller_session_id(args: &Value) -> &str {
    args.get("_session_id")
        .or_else(|| args.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
}

fn ownership_conflict_error(tab_id: &str, owner: &str, caller: &str) -> AutomationError {
    AutomationError::coded(
        "OWNERSHIP_CONFLICT",
        "conflict",
        format!(
            "ownership_conflict: tab '{tab_id}' is already claimed by session '{owner}'"
        ),
        "Release the tab from the owning session via `browser release-tab` / `browser.releaseTab()` or open a new tab.",
        false,
        Some(json!({
            "tab_id": tab_id,
            "owner_session_id": owner,
            "caller_session_id": caller,
        })),
    )
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CachedBrowserScreenshot {
    pub screenshot_id: String,
    pub origin_x: f64,
    pub origin_y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub scroll_x: f64,
    pub scroll_y: f64,
    pub is_document_space: bool,
}

impl CachedBrowserScreenshot {
    pub(crate) fn from_value(screenshot_id: String, val: &Value) -> Option<Self> {
        let scale_x = val
            .get("scale_x")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| {
                val.get("device_pixel_ratio")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0)
            })
            .unwrap_or(1.0);
        let scale_y = val
            .get("scale_y")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(scale_x);
        let origin_x = val
            .get("origin_x")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let origin_y = val
            .get("origin_y")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let scroll_x = val
            .get("scroll_x")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let scroll_y = val
            .get("scroll_y")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let is_document_space = val
            .get("coordinate_space")
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("css_document"));
        Some(Self {
            screenshot_id,
            origin_x,
            origin_y,
            scale_x,
            scale_y,
            scroll_x,
            scroll_y,
            is_document_space,
        })
    }

    pub(crate) fn map_image_to_css(&self, px: f64, py: f64) -> (f64, f64) {
        (
            self.origin_x + px / self.scale_x,
            self.origin_y + py / self.scale_y,
        )
    }

    #[cfg(test)]
    pub(crate) fn map_image_to_viewport(&self, px: f64, py: f64) -> (f64, f64) {
        let (mut x, mut y) = self.map_image_to_css(px, py);
        if self.is_document_space {
            x -= self.scroll_x;
            y -= self.scroll_y;
        }
        (x, y)
    }
}

const MAX_CACHED_SCREENSHOTS_PER_TAB: usize = 8;

pub struct BrowserService {
    pub(crate) http: CdpHttpClient,
    pub(crate) abort_switch: AbortSwitch,
    pub(crate) rate_limiter: Arc<ActionRateLimiter>,
    pub(crate) managed_child: Mutex<Option<Child>>,
    pub(crate) tab_snapshots: RwLock<HashMap<String, AxSnapshot>>,
    pub(crate) tab_snapshot_ids: RwLock<HashMap<String, String>>,
    pub(crate) tab_screenshots: RwLock<HashMap<String, Vec<CachedBrowserScreenshot>>>,
    pub(crate) snapshot_seq: std::sync::atomic::AtomicU64,
    pub(crate) screenshot_seq: std::sync::atomic::AtomicU64,
    // A claim grants control, not permission to discard an existing page.
    pub(crate) claimed_tabs: RwLock<HashMap<(String, String), TabLease>>,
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
    #[cfg(test)]
    pub(crate) active_ports_override: Mutex<Option<Vec<DevToolsActivePortInfo>>>,
    auto_recovery_lock: tokio::sync::Mutex<()>,
    resolved_endpoint_cache: RwLock<Option<(String, std::time::Instant)>>,
    pub(crate) tab_targets_cache: RwLock<HashMap<String, (Vec<CdpTargetInfo>, std::time::Instant)>>,
}

pub(crate) struct ProbedBrowserTarget {
    pub(crate) endpoint: String,
    pub(crate) connection_mode: String,
    pub(crate) browser_version: String,
    pub(crate) user_agent: Option<String>,
    pub(crate) open_tabs: usize,
}

impl BrowserService {
    pub fn new(abort_switch: AbortSwitch) -> Self {
        Self {
            http: CdpHttpClient::new(),
            abort_switch,
            rate_limiter: Arc::default(),
            managed_child: Mutex::new(None),
            tab_snapshots: RwLock::new(HashMap::new()),
            tab_snapshot_ids: RwLock::new(HashMap::new()),
            tab_screenshots: RwLock::new(HashMap::new()),
            snapshot_seq: std::sync::atomic::AtomicU64::new(0),
            screenshot_seq: std::sync::atomic::AtomicU64::new(0),
            claimed_tabs: RwLock::new(HashMap::new()),
            configured_download_dirs: RwLock::new(HashMap::new()),
            sessions: tokio::sync::Mutex::new(HashMap::new()),
            tab_locks: Mutex::new(HashMap::new()),
            network_broadcasters: Mutex::new(HashMap::new()),
            #[cfg(test)]
            active_ports_override: Mutex::new(None),
            auto_recovery_lock: tokio::sync::Mutex::new(()),
            resolved_endpoint_cache: RwLock::new(None),
            tab_targets_cache: RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn discover_active_ports(&self) -> Vec<DevToolsActivePortInfo> {
        #[cfg(test)]
        if let Some(override_ports) = self.active_ports_override.lock().clone() {
            return override_ports;
        }
        discover_devtools_active_ports()
    }

    pub(crate) async fn probe_devtools_active_ports(
        &self,
        active_ports: &[DevToolsActivePortInfo],
        include_tab_count: bool,
    ) -> Option<ProbedBrowserTarget> {
        for port_info in active_ports {
            if let Ok(ver) = self.http.probe_version(&port_info.http_endpoint).await {
                let open_tabs = if include_tab_count {
                    self.http
                        .list_tabs(&port_info.http_endpoint)
                        .await
                        .map(|t| t.len())
                        .unwrap_or(0)
                } else {
                    0
                };
                return Some(ProbedBrowserTarget {
                    endpoint: port_info.http_endpoint.clone(),
                    connection_mode: "http_cdp".to_string(),
                    browser_version: ver.browser,
                    user_agent: (!ver.user_agent.is_empty()).then_some(ver.user_agent),
                    open_tabs,
                });
            }
            if let Ok(mut session) = CdpSession::connect(&port_info.ws_url).await {
                if let Ok((ver, ua)) = session.browser_version_info().await {
                    let open_tabs = if include_tab_count {
                        session
                            .list_page_targets(&port_info.ws_url)
                            .await
                            .map(|t| t.len())
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    return Some(ProbedBrowserTarget {
                        endpoint: port_info.ws_url.clone(),
                        connection_mode: "devtools_active_port".to_string(),
                        browser_version: ver,
                        user_agent: (!ua.is_empty()).then_some(ua),
                        open_tabs,
                    });
                }
            }
        }
        None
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
        self.with_tab_session_opts(
            endpoint,
            target,
            data_dir,
            false,
            cdp_observability::DEFAULT_TAB_OP_TIMEOUT,
            op,
        )
        .await
    }

    pub(crate) async fn with_tab_session_opts<T, F>(
        &self,
        endpoint: &str,
        target: &CdpTargetInfo,
        data_dir: &Path,
        skip_codex_attach: bool,
        op_timeout: Duration,
        op: F,
    ) -> Result<T>
    where
        F: for<'a> FnMut(
            &'a mut CdpSession,
        ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
    {
        self.with_tab_session_recovery_opts(
            endpoint,
            target,
            data_dir,
            skip_codex_attach,
            false,
            op_timeout,
            op,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn with_tab_session_recovery_opts<T, F>(
        &self,
        endpoint: &str,
        target: &CdpTargetInfo,
        data_dir: &Path,
        skip_codex_attach: bool,
        allow_crashed_recovery: bool,
        op_timeout: Duration,
        mut op: F,
    ) -> Result<T>
    where
        F: for<'a> FnMut(
            &'a mut CdpSession,
        ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
    {
        let key = Self::session_pool_key(endpoint, &target.id);
        let tab_lock = self.tab_lock_for(&key);
        let deadline = tokio::time::Instant::now() + op_timeout;
        let _tab_guard = tokio::time::timeout_at(deadline, tab_lock.lock())
            .await
            .map_err(|_| {
                AutomationError::BrowserCdp(format!(
                    "tab '{}' is busy; timed out waiting for tab lock after {}ms",
                    target.id,
                    op_timeout.as_millis()
                ))
            })?;

        let work = async {
            let cached = {
                let mut guard = self.sessions.lock().await;
                let now = Instant::now();
                guard.retain(|_, entry| now.duration_since(entry.last_used) < SESSION_IDLE_TTL);
                guard.remove(&key).map(|entry| entry.session)
            }
            .filter(|s| !(allow_crashed_recovery && (s.is_target_crashed() || s.is_broken())));

            let (mut session, was_cached, did_fresh_attach) = match cached {
                Some(s) => (s, true, false),
                None => {
                    let (s, attached) = self
                        .connect_tab_with_options(
                            target,
                            data_dir,
                            skip_codex_attach,
                            false,
                            allow_crashed_recovery,
                        )
                        .await?;
                    (s, false, attached)
                }
            };
            session
                .events
                .set_network_broadcaster(self.network_broadcaster_for(&key));

            let op_started = Instant::now();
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
                        let elapsed = op_started.elapsed();
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if cdp_observability::should_retry_broken_session(
                            was_cached,
                            session.is_extension_transport(),
                            did_fresh_attach,
                            &err,
                            elapsed,
                            remaining,
                            op_timeout,
                        ) {
                            debug!(tab_id = %target.id, "CDP session broken; reconnecting once");
                            let (mut fresh, _) = self
                                .connect_tab_with_options(
                                    target,
                                    data_dir,
                                    false,
                                    true,
                                    allow_crashed_recovery,
                                )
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
                        debug!(
                            tab_id = %target.id,
                            elapsed_ms = elapsed.as_millis() as u64,
                            was_cached,
                            did_fresh_attach,
                            "CDP session broken; skipping reconnect retry to avoid latency amplification"
                        );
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
        };

        tokio::time::timeout_at(deadline, work).await.map_err(|_| {
            AutomationError::BrowserCdp(format!(
                "browser operation on tab '{}' timed out after {}ms",
                target.id,
                op_timeout.as_millis()
            ))
        })?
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
        let active_ports = self.discover_active_ports();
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
        let host_dirs = native_messaging_host_dirs();
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("bifrost"));
        self.status_with_recovery_env(
            config,
            data_dir,
            endpoint_override,
            active_ports,
            &host_dirs,
            default_native_host_registry(),
            &exe,
            false,
            DEFAULT_AUTO_CONNECT_WAIT_BUDGET,
            AUTO_CONNECT_POLL_INTERVAL,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn status_with_recovery_env(
        &self,
        config: &AutomationConfig,
        data_dir: &Path,
        endpoint_override: Option<&str>,
        active_ports: Vec<DevToolsActivePortInfo>,
        host_dirs: &[(String, std::path::PathBuf)],
        registry: Option<&dyn NativeHostRegistry>,
        bifrost_exe: &Path,
        allow_test_harness_host_write: bool,
        auto_connect_wait_budget: Duration,
        auto_connect_poll_interval: Duration,
    ) -> BrowserStatusReport {
        let explicit_endpoint = endpoint_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                config
                    .browser_use
                    .cdp_endpoint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        let mut endpoint = explicit_endpoint
            .map(|s| s.trim_end_matches('/').to_string())
            .unwrap_or_else(|| normalize_cdp_endpoint(None, config.browser_use.managed_cdp_port));
        let installed = detect_installed_browsers();
        let mut extension =
            probe_extension_bridge_status_with_dirs_and_registry(data_dir, host_dirs, registry)
                .await;
        let codex_host_manifest_present = host_dirs.iter().any(|(_, d)| {
            d.join(format!(
                "{}.json",
                crate::browser::extension::CODEX_NATIVE_HOST_NAME
            ))
            .is_file()
        }) || (!allow_test_harness_host_write
            && detect_codex_extension_host());
        let codex_extension_detected =
            extension.codex_extension_installed || codex_host_manifest_present;

        let mut connected = false;
        let mut connection_mode = "disconnected".to_string();
        let mut browser_version = None;
        let mut user_agent = None;
        let mut open_tabs = 0usize;

        if explicit_endpoint.is_none() && extension.bridge_connected {
            if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
                let (ep, mode, ver, tabs) = attach_extension_bridge_client(&client).await;
                endpoint = ep;
                connected = true;
                connection_mode = mode;
                browser_version = Some(ver);
                open_tabs = tabs;
            }
        }

        // Prefer the user's already-open browser via DevToolsActivePort before falling back
        // to the managed CDP port when no explicit endpoint override was requested.
        if !connected && explicit_endpoint.is_none() {
            if let Some(target) = self.probe_devtools_active_ports(&active_ports, true).await {
                endpoint = target.endpoint;
                connected = true;
                connection_mode = target.connection_mode;
                browser_version = Some(target.browser_version);
                user_agent = target.user_agent;
                open_tabs = target.open_tabs;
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
            }
        }

        let mut auto_recovery: Option<BrowserAutoRecoveryReport> = None;
        if !connected {
            let _recovery_guard = self.auto_recovery_lock.lock().await;
            let live_client = if explicit_endpoint.is_none() {
                match ExtensionBridgeClient::load_from(data_dir) {
                    Some(c) if c.ping().await => Some(c),
                    _ => None,
                }
            } else {
                None
            };
            let (recovery_report, recovered_client) = if let Some(client) = live_client {
                (None, Some(client))
            } else {
                attempt_codex_compat_auto_recovery(
                    config,
                    data_dir,
                    endpoint_override,
                    codex_extension_detected,
                    &extension,
                    host_dirs,
                    registry,
                    bifrost_exe,
                    allow_test_harness_host_write,
                    auto_connect_wait_budget,
                    auto_connect_poll_interval,
                )
                .await
            };
            if let Some(client) = recovered_client {
                let (ep, mode, ver, tabs) = attach_extension_bridge_client(&client).await;
                endpoint = ep;
                connected = true;
                connection_mode = mode;
                browser_version = Some(ver);
                open_tabs = tabs;
                extension = probe_extension_bridge_status_with_dirs_and_registry(
                    data_dir, host_dirs, registry,
                )
                .await;
            } else if recovery_report
                .as_ref()
                .is_some_and(|r| r.attempted && r.outcome == "enabled_waiting_extension")
            {
                extension = probe_extension_bridge_status_with_dirs_and_registry(
                    data_dir, host_dirs, registry,
                )
                .await;
            }
            auto_recovery = recovery_report;
        }

        let (setup_guidance, recommended_actions, next_steps) = if connected {
            let msg = if let Some(warning) = extension.host_version_warning.as_deref() {
                format!("Connected via {connection_mode} ({endpoint}). Warning: {warning}")
            } else {
                format!("Connected via {connection_mode} ({endpoint}).")
            };
            (msg, Vec::new(), Vec::new())
        } else {
            build_disconnected_guidance(
                &extension,
                codex_extension_detected,
                auto_recovery.as_ref(),
                config.browser_use.managed_cdp_port,
            )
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
            auto_recovery: if connected {
                auto_recovery.filter(|r| r.attempted)
            } else {
                auto_recovery
            },
            recommended_actions,
            next_steps,
            managed_profile_dir: config.managed_profile_dir(data_dir).display().to_string(),
        }
    }

    pub(crate) fn invalidate_endpoint_cache(&self) {
        *self.resolved_endpoint_cache.write() = None;
    }

    pub(crate) fn invalidate_tab_targets_cache(&self, endpoint: Option<&str>) {
        let mut cache = self.tab_targets_cache.write();
        if let Some(ep) = endpoint {
            cache.remove(ep);
        } else {
            cache.clear();
        }
    }

    async fn resolve_endpoint(
        &self,
        args: &Value,
        config: &AutomationConfig,
        data_dir: &Path,
    ) -> Result<String> {
        const ENDPOINT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);
        if let Some(ep) = args
            .get("endpoint")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
        {
            return Ok(ep);
        }
        let default_ep = normalize_cdp_endpoint(
            config.browser_use.cdp_endpoint.as_deref(),
            config.browser_use.managed_cdp_port,
        );
        if config
            .browser_use
            .cdp_endpoint
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            return Ok(default_ep);
        }
        if let Some((cached_ep, at)) = self.resolved_endpoint_cache.read().clone() {
            if at.elapsed() < ENDPOINT_CACHE_TTL {
                return Ok(cached_ep);
            }
        }
        if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
            if client.ping().await {
                let label = match client.mode {
                    BridgeProtocolMode::Bifrost => "bifrost_extension",
                    BridgeProtocolMode::CodexCompat => "codex_extension",
                };
                let ep = format!("{EXTENSION_ENDPOINT_PREFIX}{label}");
                *self.resolved_endpoint_cache.write() =
                    Some((ep.clone(), std::time::Instant::now()));
                return Ok(ep);
            }
        }
        let active_ports = self.discover_active_ports();
        if let Some(target) = self.probe_devtools_active_ports(&active_ports, false).await {
            *self.resolved_endpoint_cache.write() =
                Some((target.endpoint.clone(), std::time::Instant::now()));
            return Ok(target.endpoint);
        }
        if self.http.probe_version(&default_ep).await.is_ok() {
            *self.resolved_endpoint_cache.write() =
                Some((default_ep.clone(), std::time::Instant::now()));
            return Ok(default_ep);
        }
        let report = self
            .status_with_active_ports(config, data_dir, None, active_ports)
            .await;
        if report.connected {
            Ok(report.endpoint)
        } else {
            Err(build_browser_not_connected_error(&report))
        }
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;

async fn attach_extension_bridge_client(
    client: &ExtensionBridgeClient,
) -> (String, String, String, usize) {
    let label = match client.mode {
        BridgeProtocolMode::Bifrost => "bifrost_extension",
        BridgeProtocolMode::CodexCompat => "codex_extension",
    };
    let endpoint = format!("{EXTENSION_ENDPOINT_PREFIX}{label}");
    let version = format!("Browser Extension ({label})");
    let open_tabs = client
        .call("listTabs", json!({}))
        .await
        .map(|v| normalize_extension_tabs(&v).len())
        .unwrap_or(0);
    (endpoint, label.to_string(), version, open_tabs)
}
