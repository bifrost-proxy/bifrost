pub mod cdp;
pub mod cdp_actions;
pub(crate) mod cdp_ax;
pub mod cdp_content;
pub(crate) mod cdp_dom;
pub(crate) mod cdp_events;
pub mod cdp_extra;
pub(crate) mod cdp_forms;
pub(crate) mod cdp_input;
pub(crate) mod cdp_observability;
pub(crate) mod cdp_oopif;
pub(crate) mod cdp_screenshot;
pub(crate) mod cdp_shadow;
pub mod discovery;
pub(crate) mod download_state;
pub mod extension;
pub(crate) mod extension_host;
pub mod extension_launcher;
pub(crate) mod proxy_trust;
pub mod recovery;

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
use crate::browser::cdp::{is_extension_session_broken_error, CdpSession};
use crate::browser::cdp_actions::{
    dispatch_tab_command, AxCaptureOptions, ResolvedTabIndices, DEFAULT_AX_MAX_DEPTH,
    DEFAULT_AX_MAX_NODES,
};
use crate::browser::cdp_extra::{ResolvedElementRef, DEFAULT_HISTORY_LIMIT};
use crate::browser::discovery::{
    detect_codex_extension_host, detect_installed_browsers, discover_browser_profiles,
    discover_devtools_active_ports, normalize_cdp_endpoint, parse_history_scope, CdpHttpClient,
    CdpTargetInfo, DevToolsActivePortInfo, InstalledBrowser,
};
use crate::browser::extension::{
    annotate_codex_dialog_error, default_native_host_registry, is_codex_close_race_error,
    is_codex_dialog_cleanup_error, is_codex_not_attached_error, native_messaging_host_dirs,
    normalize_extension_tabs, probe_extension_bridge_status_with_dirs_and_registry,
    BridgeProtocolMode, ExtensionBridgeClient, ExtensionBridgeStatus, NativeHostRegistry,
};
use crate::browser::recovery::{
    attempt_codex_compat_auto_recovery, build_browser_not_connected_error,
    build_disconnected_guidance, BrowserAutoRecoveryReport, BrowserRecoveryAction,
    AUTO_CONNECT_POLL_INTERVAL, DEFAULT_AUTO_CONNECT_WAIT_BUDGET,
};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::policy::{
    browser_action_tier, enforce_browser_operation_origin_policy, enforce_origin_capability,
    enforce_origin_policy, enforce_scope, AbortSwitch, ActionRateLimiter, ActionTier,
    AutomationScope,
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
use crate::browser::download_state::{
    remove_persisted_tab_download_dir, save_persisted_download_dir,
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
            let (recovery_report, recovered_client) = attempt_codex_compat_auto_recovery(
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
            .await;
            if let Some(client) = recovered_client {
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

    async fn resolve_endpoint(
        &self,
        args: &Value,
        config: &AutomationConfig,
        data_dir: &Path,
    ) -> Result<String> {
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
        if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
            if client.ping().await {
                let label = match client.mode {
                    BridgeProtocolMode::Bifrost => "bifrost_extension",
                    BridgeProtocolMode::CodexCompat => "codex_extension",
                };
                return Ok(format!("{EXTENSION_ENDPOINT_PREFIX}{label}"));
            }
        }
        let active_ports = self.discover_active_ports();
        if let Some(target) = self.probe_devtools_active_ports(&active_ports, false).await {
            return Ok(target.endpoint);
        }
        if self.http.probe_version(&default_ep).await.is_ok() {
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
        let normalized_args = normalize_browser_args(op, args);
        let args = &normalized_args;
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

        if tier == ActionTier::Control && op != "batch" {
            self.rate_limiter.check_and_record_for(
                "browser_use",
                config.browser_use.max_actions_per_minute,
                Some(data_dir),
            )?;
        }
        let caller_sid = extract_caller_session_id(args).to_string();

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
                let (was_claimed, released_ep) = {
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
                    if let Some(ref k) = key {
                        if let Some(lease) = claims.get(k) {
                            if lease.session_id != caller_sid {
                                return Err(ownership_conflict_error(
                                    tab_id,
                                    &lease.session_id,
                                    &caller_sid,
                                ));
                            }
                        }
                    }
                    let ep_owned = key.as_ref().map(|(ep, _)| ep.clone());
                    let removed = key.is_some_and(|k| claims.remove(&k).is_some());
                    (removed, ep_owned)
                };
                if released_ep
                    .as_deref()
                    .is_some_and(|ep| ep.starts_with(EXTENSION_ENDPOINT_PREFIX))
                    || args["endpoint"]
                        .as_str()
                        .is_some_and(|ep| ep.starts_with(EXTENSION_ENDPOINT_PREFIX))
                {
                    if let (Some(client), Ok(numeric_id)) = (
                        ExtensionBridgeClient::load_from(data_dir),
                        tab_id.parse::<i64>(),
                    ) {
                        if let Err(err) = client
                            .call(
                                "releaseTab",
                                json!({ "tabId": numeric_id, "callerSessionId": caller_sid }),
                            )
                            .await
                        {
                            let lower = err.to_string().to_ascii_lowercase();
                            if lower.contains("ownership_conflict")
                                || lower.contains("ownership conflict")
                            {
                                return Err(err);
                            }
                        }
                    }
                }
                return Ok(json!({
                    "tab_id": tab_id,
                    "claimed": false,
                    "was_claimed": was_claimed,
                }));
            }
            "launch" => {
                let options = crate::browser::proxy_trust::parse_launch_options(args, proxy_port)?;
                return Box::pin(self.launch_browser(config, data_dir, options)).await;
            }
            "batch" => {
                return Box::pin(self.exec_batch(args, scope, config, data_dir, proxy_port)).await;
            }
            _ => {}
        }

        let endpoint = Box::pin(self.resolve_endpoint(args, config, data_dir)).await?;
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
                if let Some(existing) = self
                    .claimed_tabs
                    .read()
                    .get(&(endpoint.clone(), tab_id.into()))
                {
                    if existing.session_id != caller_sid {
                        return Err(ownership_conflict_error(
                            tab_id,
                            &existing.session_id,
                            &caller_sid,
                        ));
                    }
                }
                if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
                    if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
                        if client.ping().await {
                            let numeric_id_opt = match (client.mode, tab_id.parse::<i64>()) {
                                (_, Ok(n)) => Some(n),
                                (BridgeProtocolMode::CodexCompat, Err(_)) => {
                                    return Err(AutomationError::InvalidArgument(format!(
                                        "invalid extension tab_id '{tab_id}'"
                                    )));
                                }
                                (BridgeProtocolMode::Bifrost, Err(_)) => None,
                            };
                            if let Some(numeric_id) = numeric_id_opt {
                                let host_op = if client.mode == BridgeProtocolMode::CodexCompat {
                                    "claimUserTab"
                                } else {
                                    "claimTab"
                                };
                                if let Err(err) = client
                                    .call(
                                        host_op,
                                        json!({ "tabId": numeric_id, "callerSessionId": caller_sid }),
                                    )
                                    .await
                                {
                                    let lower = err.to_string().to_ascii_lowercase();
                                    let legacy_unknown = client.mode != BridgeProtocolMode::CodexCompat
                                        && (lower.contains("unknown")
                                            || lower.contains("unsupported")
                                            || lower.contains("not implemented"));
                                    if !legacy_unknown {
                                        return Err(err);
                                    }
                                }
                            }
                        }
                    }
                }
                self.claimed_tabs
                    .write()
                    .entry((endpoint, tab_id.into()))
                    .or_insert_with(|| TabLease {
                        origin: TabOrigin::User,
                        session_id: caller_sid.clone(),
                    });
                Ok(json!({
                    "tab_id": tab_id,
                    "url": matched_tab.url,
                    "title": matched_tab.title,
                    "claimed": true,
                }))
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
                let active = args.get("active").and_then(Value::as_bool);
                enforce_origin_policy(&config.browser_use, url)?;
                let tab = self
                    .open_tab_any_with_active(
                        &endpoint,
                        data_dir,
                        url,
                        active,
                        Some(&caller_sid),
                        claim,
                    )
                    .await?;
                if claim && !tab.id.is_empty() {
                    self.claimed_tabs.write().insert(
                        (endpoint, tab.id.clone()),
                        TabLease {
                            origin: TabOrigin::Temporary,
                            session_id: caller_sid.clone(),
                        },
                    );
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
                self.tab_snapshot_ids.write().remove(tab_id);
                self.tab_screenshots.write().remove(tab_id);
                remove_persisted_tab_download_dir(data_dir, tab_id);
                self.remove_tab_sessions(&endpoint, tab_id).await;
                Ok(closed)
            }
            "finalize_tabs" => {
                Box::pin(self.exec_finalize_tabs(&endpoint, data_dir, &caller_sid)).await
            }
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
                    enforce_browser_operation_origin_policy(
                        &config.browser_use,
                        &target.url,
                        op,
                        args,
                    )?;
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
                let cached_tab_shots = self
                    .tab_screenshots
                    .read()
                    .get(&tab_id)
                    .cloned()
                    .unwrap_or_default();
                let needs_live_doc_scroll = apply_cached_browser_coordinate_space(
                    &op_owned,
                    &mut args_owned,
                    &cached_tab_shots,
                )?;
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
                let allow_crashed_recovery = is_crash_recovery_operation(&op_owned, &args_owned);
                let op_timeout = cdp_observability::tab_op_timeout_for(&op_owned, &args_owned);
                let res = Box::pin(self.with_tab_session_recovery_opts(
                    &endpoint,
                    &target,
                    data_dir,
                    skip_codex_attach,
                    allow_crashed_recovery,
                    op_timeout,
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
                            if !allow_crashed_recovery {
                                if let Some(ref dir_str) = replay_dir {
                                    if session.configured_download_dir.as_deref()
                                        != Some(dir_str.as_str())
                                    {
                                        if let Err(err) =
                                            session.apply_download_behavior(dir_str).await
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
                            }
                            let mut dispatch_args = a;
                            if needs_live_doc_scroll {
                                let viewport = session.read_viewport_metrics_full().await;
                                let (sx, sy) = viewport
                                    .map(|v| (v.scroll_x, v.scroll_y))
                                    .unwrap_or((0.0, 0.0));
                                apply_document_scroll_offset(&op_s, &mut dispatch_args, sx, sy);
                            }
                            let cmd_res =
                                dispatch_tab_command(session, &op_s, &tid, &dispatch_args, &idx).await?;
                            if allow_crashed_recovery {
                                if let Some(ref dir_str) = replay_dir {
                                    if !session.is_broken()
                                        && session.configured_download_dir.as_deref()
                                            != Some(dir_str.as_str())
                                    {
                                        let _ = session.apply_download_behavior(dir_str).await;
                                    }
                                }
                            }
                            Ok(cmd_res)
                        })
                    },
                ))
                .await;
                let mut res = res;
                if op == "screenshot" {
                    if let Ok(ref mut val) = res {
                        self.record_tab_screenshot(&target.id, val);
                    }
                }
                if op == "navigate" {
                    if let Ok(ref val) = res {
                        if let Some(final_url) = val.get("url").and_then(Value::as_str) {
                            let requested_url =
                                args.get("url").and_then(Value::as_str).unwrap_or("");
                            if enforce_origin_policy(&config.browser_use, final_url).is_err() {
                                let msg = if final_url != requested_url {
                                    "navigation redirected to a disallowed origin not permitted by browser_use.allowed_origins".to_string()
                                } else {
                                    "navigation target origin is not permitted by browser_use.allowed_origins".to_string()
                                };
                                return Err(AutomationError::PolicyDenied(msg));
                            }
                            enforce_origin_capability(&config.browser_use, final_url, op)?;
                        }
                    }
                }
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
        let interactive_only = args
            .get("interactive_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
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

        let state_timeout = cdp_observability::tab_op_timeout_for("state", args);
        let (snapshot, screenshot, pending_dialog, console_error_count) = self
            .with_tab_session_opts(
                endpoint,
                &target,
                data_dir,
                false,
                state_timeout,
                |session| {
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
                },
            )
            .await?;

        let (view_snapshot, total_element_count, snapshot_id, ax_text, is_diff) = {
            let mut cache = self.tab_snapshots.write();
            let mut id_cache = self.tab_snapshot_ids.write();
            let prev = cache.get(&target.id).cloned();
            // A modal prevents fresh AX capture. Keep the same page's tree
            // visible so incremental clients retain the correct diff baseline.
            let (snapshot, sid) = if pending_dialog.is_some() {
                let existing = prev
                    .as_ref()
                    .filter(|s| s.url.as_deref() == Some(&target.url))
                    .cloned()
                    .unwrap_or(snapshot);
                let existing_id = id_cache
                    .get(&target.id)
                    .cloned()
                    .unwrap_or_else(|| self.next_snapshot_id());
                (existing, existing_id)
            } else {
                let next_id = self.next_snapshot_id();
                cache.insert(target.id.clone(), snapshot.clone());
                id_cache.insert(target.id.clone(), next_id.clone());
                (snapshot, next_id)
            };
            let total_count = snapshot.elements.len();
            let base_view = if interactive_only {
                snapshot.filter_interactive()
            } else {
                snapshot.clone()
            };
            if let Some(q) = query.as_deref() {
                let filtered = base_view.filter_query(q);
                let text = filtered.render_full();
                (filtered, total_count, sid, text, false)
            } else if interactive_only {
                let text = base_view.render_full();
                (base_view, total_count, sid, text, false)
            } else {
                let (text, diffed) = if disable_diff || pending_dialog.is_some() {
                    (snapshot.render_full(), false)
                } else {
                    snapshot.render_diff(prev.as_ref())
                };
                (snapshot, total_count, sid, text, diffed)
            }
        };

        let include_snapshot = args.get("include_snapshot").and_then(Value::as_bool);
        let emit_snapshot = include_snapshot.unwrap_or(false);
        let mut payload = json!({
            "tab_id": target.id,
            "snapshot_id": snapshot_id,
            "title": target.title,
            "url": target.url,
            "ax_text": ax_text,
            "is_diff": is_diff,
            "interactive_only": interactive_only,
            "element_count": view_snapshot.elements.len(),
            "total_element_count": total_element_count,
            "focused_element": view_snapshot.focused_element,
            "pending_dialog": pending_dialog,
            "console_error_count": console_error_count,
        });
        if let Some(shot) = screenshot {
            let mut shot_val = serde_json::to_value(shot)?;
            self.record_tab_screenshot(&target.id, &mut shot_val);
            payload["screenshot"] = shot_val;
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
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch --isolated-profile` to start an isolated browser."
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

    pub(crate) async fn open_tab_any_with_active(
        &self,
        endpoint: &str,
        data_dir: &Path,
        url: &str,
        active: Option<bool>,
        caller_session_id: Option<&str>,
        claim: bool,
    ) -> Result<CdpTargetInfo> {
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp(
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch --isolated-profile` to start an isolated browser."
                        .to_string(),
                )
            })?;
            let mut create_params = json!({ "url": url, "claim": claim });
            if let Some(csid) = caller_session_id {
                create_params["callerSessionId"] = json!(csid);
            }
            if let Some(flag) = active {
                create_params["active"] = json!(flag);
            }
            let val = client.call("createTab", create_params).await?;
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
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch --isolated-profile` to start an isolated browser."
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
        Ok(self
            .connect_tab_with_options(target, data_dir, false, false, false)
            .await?
            .0)
    }

    async fn connect_tab_with_options(
        &self,
        target: &CdpTargetInfo,
        data_dir: &Path,
        skip_codex_attach: bool,
        force_attach: bool,
        allow_crashed_recovery: bool,
    ) -> Result<(CdpSession, bool)> {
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
            let mut did_attach = false;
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
                    did_attach = true;
                }
            }
            return Ok((
                CdpSession::from_extension_bridge(client, numeric_id),
                did_attach,
            ));
        }
        let mut session = CdpSession::connect(ws_url).await?;
        if ws_url.contains("/devtools/browser/") {
            session.attach_to_target(&target.id).await?;
        }
        if !allow_crashed_recovery {
            session.enable_default_domains().await?;
        }
        Ok((session, false))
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

    pub(crate) fn next_snapshot_id(&self) -> String {
        let seq = self
            .snapshot_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        format!("bs_snap_{seq}")
    }

    pub(crate) fn next_screenshot_id(&self) -> String {
        let seq = self
            .screenshot_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        format!("bs_{seq}")
    }

    pub(crate) fn record_tab_screenshot(&self, tab_id: &str, shot_val: &mut Value) {
        let sid = self.next_screenshot_id();
        if let Some(cached) = CachedBrowserScreenshot::from_value(sid.clone(), shot_val) {
            let mut map = self.tab_screenshots.write();
            let list = map.entry(tab_id.to_string()).or_default();
            list.push(cached);
            if list.len() > MAX_CACHED_SCREENSHOTS_PER_TAB {
                let overflow = list.len() - MAX_CACHED_SCREENSHOTS_PER_TAB;
                list.drain(0..overflow);
            }
        }
        if let Some(obj) = shot_val.as_object_mut() {
            obj.insert("screenshot_id".to_string(), json!(sid));
        }
    }

    pub(crate) fn validate_tab_snapshot_id(&self, tab_id: &str, args: &Value) -> Result<()> {
        let Some(expected) = args
            .get("snapshot_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let current = self.tab_snapshot_ids.read().get(tab_id).cloned();
        if current.as_deref() != Some(expected) {
            return Err(AutomationError::coded(
                "STALE_SNAPSHOT",
                "conflict",
                format!(
                    "stale snapshot_id '{expected}' for tab '{tab_id}' (current: '{}'); AX element indices may have shifted",
                    current.as_deref().unwrap_or("none")
                ),
                "Call `browser state` to refresh the accessibility tree and retry with the new snapshot_id and element_index.",
                true,
                Some(json!({
                    "tab_id": tab_id,
                    "expected_snapshot_id": expected,
                    "current_snapshot_id": current,
                })),
            ));
        }
        Ok(())
    }

    fn resolve_tab_indices(&self, tab_id: &str, args: &Value) -> Result<ResolvedTabIndices> {
        let uses_index = args.get("element_index").and_then(Value::as_u64).is_some()
            || args
                .get("from_element_index")
                .and_then(Value::as_u64)
                .is_some()
            || args
                .get("to_element_index")
                .and_then(Value::as_u64)
                .is_some();
        if uses_index {
            self.validate_tab_snapshot_id(tab_id, args)?;
        }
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

/// Normalizes structured locator objects (`target`, `from`, `to`) and polymorphic single/array
/// selection inputs (`values`/`labels`/`indices`) into canonical flat keys while keeping all
/// legacy flat parameters 100% compatible.
pub(crate) fn normalize_browser_args(op: &str, args: &Value) -> Value {
    let Some(obj) = args.as_object() else {
        return args.clone();
    };
    let has_target = obj.get("target").is_some_and(Value::is_object);
    let has_from_to = op == "drag"
        && (obj.get("from").is_some_and(Value::is_object)
            || obj.get("to").is_some_and(Value::is_object));
    let has_poly_select = op == "select_option"
        && (obj.get("values").is_some_and(Value::is_string)
            || obj.get("labels").is_some_and(Value::is_string)
            || obj.get("indices").is_some_and(Value::is_number)
            || obj.get("value").is_some_and(Value::is_array)
            || obj.get("label").is_some_and(Value::is_array)
            || obj.get("index").is_some_and(Value::is_array));
    if !has_target && !has_from_to && !has_poly_select {
        return args.clone();
    }
    let mut out = obj.clone();
    if let Some(target_obj) = out.remove("target").and_then(|v| match v {
        Value::Object(m) => Some(m),
        _ => None,
    }) {
        if !out.contains_key("element_index") {
            if let Some(idx) = target_obj
                .get("element_index")
                .or_else(|| target_obj.get("index"))
            {
                out.insert("element_index".to_string(), idx.clone());
            }
        }
        if !out.contains_key("selector") {
            if let Some(sel) = target_obj.get("selector") {
                out.insert("selector".to_string(), sel.clone());
            }
        }
        if !out.contains_key("x") {
            if let Some(x) = target_obj.get("x") {
                out.insert("x".to_string(), x.clone());
            }
        }
        if !out.contains_key("y") {
            if let Some(y) = target_obj.get("y") {
                out.insert("y".to_string(), y.clone());
            }
        }
        if !out.contains_key("coordinate_space") {
            if let Some(cs) = target_obj
                .get("coordinate_space")
                .or_else(|| target_obj.get("space"))
            {
                out.insert("coordinate_space".to_string(), cs.clone());
            }
        }
        if !out.contains_key("screenshot_id") {
            if let Some(sid) = target_obj.get("screenshot_id") {
                out.insert("screenshot_id".to_string(), sid.clone());
            }
        }
        if !out.contains_key("snapshot_id") {
            if let Some(sid) = target_obj.get("snapshot_id") {
                out.insert("snapshot_id".to_string(), sid.clone());
            }
        }
    }
    if op == "drag" {
        for (key, prefix) in [("from", "from_"), ("to", "to_")] {
            if let Some(loc) = out.remove(key).and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            }) {
                if !out.contains_key(&format!("{prefix}element_index")) {
                    if let Some(idx) = loc.get("element_index").or_else(|| loc.get("index")) {
                        out.insert(format!("{prefix}element_index"), idx.clone());
                    }
                }
                if !out.contains_key(&format!("{prefix}selector")) {
                    if let Some(sel) = loc.get("selector") {
                        out.insert(format!("{prefix}selector"), sel.clone());
                    }
                }
                if !out.contains_key(&format!("{prefix}x")) {
                    if let Some(x) = loc.get("x") {
                        out.insert(format!("{prefix}x"), x.clone());
                    }
                }
                if !out.contains_key(&format!("{prefix}y")) {
                    if let Some(y) = loc.get("y") {
                        out.insert(format!("{prefix}y"), y.clone());
                    }
                }
                if !out.contains_key("coordinate_space") {
                    if let Some(cs) = loc.get("coordinate_space").or_else(|| loc.get("space")) {
                        out.insert("coordinate_space".to_string(), cs.clone());
                    }
                }
                if !out.contains_key("screenshot_id") {
                    if let Some(sid) = loc.get("screenshot_id") {
                        out.insert("screenshot_id".to_string(), sid.clone());
                    }
                }
                if !out.contains_key("snapshot_id") {
                    if let Some(sid) = loc.get("snapshot_id") {
                        out.insert("snapshot_id".to_string(), sid.clone());
                    }
                }
            }
        }
    }
    if op == "select_option" {
        for (singular, plural) in [
            ("value", "values"),
            ("label", "labels"),
            ("index", "indices"),
        ] {
            if out.get(singular).is_some_and(Value::is_array) {
                if let Some(arr) = out.remove(singular) {
                    if !out.contains_key(plural) {
                        out.insert(plural.to_string(), arr);
                    }
                }
            }
        }
        for key in ["values", "labels", "indices"] {
            if let Some(val) = out.get(key) {
                if val.is_string() || val.is_number() {
                    let wrapped = Value::Array(vec![val.clone()]);
                    out.insert(key.to_string(), wrapped);
                }
            }
        }
    }
    Value::Object(out)
}

/// Applies `coordinate_space` (`viewport` | `document` | `image`) to browser pointer operations.
/// Returns `Ok(true)` when `document` space needs live viewport scroll offsets inside the CDP session.
pub(crate) fn apply_cached_browser_coordinate_space(
    op: &str,
    args: &mut Value,
    cached_shots: &[CachedBrowserScreenshot],
) -> Result<bool> {
    if !matches!(op, "click" | "hover" | "drag" | "scroll") {
        return Ok(false);
    }
    let Some(raw_space) = args
        .get("coordinate_space")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(false);
    };
    let space = raw_space.to_ascii_lowercase();
    match space.as_str() {
        "viewport" | "css_viewport" => Ok(false),
        "document" | "css_document" => {
            let has_points = has_pointer_coords(op, args);
            Ok(has_points)
        }
        "image" => {
            if !has_pointer_coords(op, args) {
                return Ok(false);
            }
            let req_sid = args
                .get("screenshot_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let shot = match req_sid {
                Some(sid) => cached_shots
                    .iter()
                    .rev()
                    .find(|s| s.screenshot_id == sid)
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(format!(
                            "screenshot_id '{sid}' not found in recent tab screenshots; capture a fresh screenshot first"
                        ))
                    })?,
                None => cached_shots.last().ok_or_else(|| {
                    AutomationError::InvalidArgument(
                        "coordinate_space 'image' requires a prior browser screenshot for this tab"
                            .to_string(),
                    )
                })?,
            };
            if let Some(obj) = args.as_object_mut() {
                if op == "drag" {
                    if let (Some(fx), Some(fy)) = (
                        obj.get("from_x").and_then(Value::as_f64),
                        obj.get("from_y").and_then(Value::as_f64),
                    ) {
                        let (mx, my) = shot.map_image_to_css(fx, fy);
                        obj.insert("from_x".to_string(), json!(mx));
                        obj.insert("from_y".to_string(), json!(my));
                    }
                    if let (Some(tx), Some(ty)) = (
                        obj.get("to_x").and_then(Value::as_f64),
                        obj.get("to_y").and_then(Value::as_f64),
                    ) {
                        let (mx, my) = shot.map_image_to_css(tx, ty);
                        obj.insert("to_x".to_string(), json!(mx));
                        obj.insert("to_y".to_string(), json!(my));
                    }
                } else if let (Some(x), Some(y)) = (
                    obj.get("x").and_then(Value::as_f64),
                    obj.get("y").and_then(Value::as_f64),
                ) {
                    let (mx, my) = shot.map_image_to_css(x, y);
                    obj.insert("x".to_string(), json!(mx));
                    obj.insert("y".to_string(), json!(my));
                }
            }
            Ok(shot.is_document_space)
        }
        other => Err(AutomationError::InvalidArgument(format!(
            "invalid browser coordinate_space '{other}' (expected 'viewport', 'document', or 'image')"
        ))),
    }
}

fn has_pointer_coords(op: &str, args: &Value) -> bool {
    if op == "drag" {
        (args.get("from_x").and_then(Value::as_f64).is_some()
            && args.get("from_y").and_then(Value::as_f64).is_some())
            || (args.get("to_x").and_then(Value::as_f64).is_some()
                && args.get("to_y").and_then(Value::as_f64).is_some())
    } else {
        args.get("x").and_then(Value::as_f64).is_some()
            && args.get("y").and_then(Value::as_f64).is_some()
    }
}

pub(crate) fn apply_document_scroll_offset(
    op: &str,
    args: &mut Value,
    scroll_x: f64,
    scroll_y: f64,
) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };
    if op == "drag" {
        if let (Some(fx), Some(fy)) = (
            obj.get("from_x").and_then(Value::as_f64),
            obj.get("from_y").and_then(Value::as_f64),
        ) {
            obj.insert("from_x".to_string(), json!(fx - scroll_x));
            obj.insert("from_y".to_string(), json!(fy - scroll_y));
        }
        if let (Some(tx), Some(ty)) = (
            obj.get("to_x").and_then(Value::as_f64),
            obj.get("to_y").and_then(Value::as_f64),
        ) {
            obj.insert("to_x".to_string(), json!(tx - scroll_x));
            obj.insert("to_y".to_string(), json!(ty - scroll_y));
        }
    } else if let (Some(x), Some(y)) = (
        obj.get("x").and_then(Value::as_f64),
        obj.get("y").and_then(Value::as_f64),
    ) {
        obj.insert("x".to_string(), json!(x - scroll_x));
        obj.insert("y".to_string(), json!(y - scroll_y));
    }
}

pub(crate) fn is_crash_recovery_operation(op: &str, args: &Value) -> bool {
    match op {
        "reload" | "navigate" => true,
        "cdp" => matches!(
            args.get("method").and_then(Value::as_str),
            Some("Page.reload" | "Page.navigate")
        ),
        _ => false,
    }
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
