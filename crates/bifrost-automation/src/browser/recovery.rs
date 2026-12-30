use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, info, warn};

use crate::browser::extension::{
    enable_codex_compat_bridge_in_with_registry, restart_stale_upstream_codex_hosts,
    ExtensionBridgeClient, ExtensionBridgeStatus,
    NativeHostRegistry, CHROME_STORE_CODEX_URL, EDGE_ADDONS_CODEX_URL,
};
use crate::browser::extension_launcher::is_cargo_test_harness_binary;
use crate::browser::BrowserStatusReport;
use crate::config::{AutomationConfig, AutomationError};

pub const DISABLE_AUTO_CODEX_COMPAT_ENV: &str = "BIFROST_DISABLE_AUTO_CODEX_COMPAT";
pub const AUTO_CONNECT_BASE_COOLDOWN_MS: u64 = 30_000;
pub const AUTO_CONNECT_MAX_COOLDOWN_MS: u64 = 300_000;
pub const DEFAULT_AUTO_CONNECT_WAIT_BUDGET: Duration = Duration::from_millis(1_500);
pub const AUTO_CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserAutoRecoveryReport {
    pub attempted: bool,
    pub strategy: String,
    pub outcome: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserRecoveryAction {
    pub id: String,
    /// `"recommended"` or `"fallback"`.
    pub kind: String,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoConnectState {
    pub last_attempt_ms: u64,
    pub last_outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub consecutive_failures: u32,
}

pub fn auto_connect_state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("run").join("browser-auto-connect.json")
}

pub fn load_auto_connect_state(data_dir: &Path) -> Option<AutoConnectState> {
    let raw = std::fs::read_to_string(auto_connect_state_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn save_auto_connect_state(data_dir: &Path, state: &AutoConnectState) {
    let path = auto_connect_state_path(data_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(state) {
        let tmp = path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
        if std::fs::write(&tmp, raw).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

pub fn clear_auto_connect_state(data_dir: &Path) {
    let _ = std::fs::remove_file(auto_connect_state_path(data_dir));
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn auto_connect_cooldown_ms(consecutive_failures: u32) -> u64 {
    let shift = consecutive_failures.saturating_sub(1).min(4);
    AUTO_CONNECT_BASE_COOLDOWN_MS
        .saturating_mul(1u64 << shift)
        .min(AUTO_CONNECT_MAX_COOLDOWN_MS)
}

pub fn remaining_cooldown_ms(state: &AutoConnectState, now_ms: u64) -> Option<u64> {
    if state.last_attempt_ms == 0 || now_ms < state.last_attempt_ms {
        return None;
    }
    let cooldown = auto_connect_cooldown_ms(state.consecutive_failures);
    let elapsed = now_ms - state.last_attempt_ms;
    (elapsed < cooldown).then_some(cooldown - elapsed)
}

pub fn is_auto_codex_compat_env_disabled() -> bool {
    std::env::var(DISABLE_AUTO_CODEX_COMPAT_ENV)
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

pub(crate) fn should_skip_real_home_in_test_harness(exe: &Path) -> bool {
    let has_override =
        std::env::var_os("BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE").is_some_and(|v| !v.is_empty());
    !has_override && is_cargo_test_harness_binary(exe)
}

pub(crate) async fn poll_extension_bridge_connected(
    data_dir: &Path,
    wait_budget: Duration,
    poll_interval: Duration,
) -> Option<ExtensionBridgeClient> {
    let deadline = tokio::time::Instant::now() + wait_budget;
    let step = poll_interval.max(Duration::from_millis(20));
    loop {
        if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
            if client.ping().await {
                return Some(client);
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return None;
        }
        tokio::time::sleep(step.min(deadline - now)).await;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn attempt_codex_compat_auto_recovery(
    config: &AutomationConfig,
    data_dir: &Path,
    endpoint_override: Option<&str>,
    codex_extension_detected: bool,
    extension: &ExtensionBridgeStatus,
    host_dirs: &[(String, PathBuf)],
    registry: Option<&dyn NativeHostRegistry>,
    bifrost_exe: &Path,
    allow_test_harness_host_write: bool,
    wait_budget: Duration,
    poll_interval: Duration,
) -> (
    Option<BrowserAutoRecoveryReport>,
    Option<ExtensionBridgeClient>,
) {
    if !config.browser_use.enabled
        || endpoint_override.is_some()
        || config.browser_use.cdp_endpoint.is_some()
        || !codex_extension_detected
    {
        return (None, None);
    }

    if extension.codex_compat_enabled {
        return (
            Some(BrowserAutoRecoveryReport {
                attempted: false,
                strategy: "codex_compat".to_string(),
                outcome: "already_enabled_waiting_extension".to_string(),
                message: "Codex extension compatibility bridge is already enabled; waiting for Chrome/Edge extension to connect.".to_string(),
                error: None,
            }),
            None,
        );
    }

    if !config.browser_use.auto_enable_codex_compat || is_auto_codex_compat_env_disabled() {
        return (
            Some(BrowserAutoRecoveryReport {
                attempted: false,
                strategy: "codex_compat".to_string(),
                outcome: "disabled_by_config".to_string(),
                message: "Codex extension detected locally, but automatic codex_compat activation is disabled (run `bifrost remote setup --enable-codex-compat` to opt back in).".to_string(),
                error: None,
            }),
            None,
        );
    }

    if !allow_test_harness_host_write && should_skip_real_home_in_test_harness(bifrost_exe) {
        debug!(
            "skipping codex_compat auto-recovery in cargo test harness without host dir override"
        );
        return (None, None);
    }

    let now_ms = now_epoch_ms();
    let prev_state = load_auto_connect_state(data_dir);
    if let Some(ref st) = prev_state {
        if let Some(rem_ms) = remaining_cooldown_ms(st, now_ms) {
            return (
                Some(BrowserAutoRecoveryReport {
                    attempted: false,
                    strategy: "codex_compat".to_string(),
                    outcome: "skipped_cooldown".to_string(),
                    message: format!(
                        "Codex extension compatibility auto-enable recently ran (outcome: {}); skipping retry for {}s to avoid retry loops.",
                        st.last_outcome,
                        rem_ms.div_ceil(1_000)
                    ),
                    error: st.last_error.clone(),
                }),
                None,
            );
        }
    }

    match enable_codex_compat_bridge_in_with_registry(data_dir, bifrost_exe, host_dirs, registry) {
        Ok(written) if written.is_empty() => {
            let failures = prev_state
                .as_ref()
                .map(|s| s.consecutive_failures.saturating_add(1))
                .unwrap_or(1);
            let err_msg =
                "no writable Chromium NativeMessagingHosts directory was found".to_string();
            save_auto_connect_state(
                data_dir,
                &AutoConnectState {
                    last_attempt_ms: now_ms,
                    last_outcome: "failed".to_string(),
                    last_error: Some(err_msg.clone()),
                    consecutive_failures: failures,
                },
            );
            (
                Some(BrowserAutoRecoveryReport {
                    attempted: true,
                    strategy: "codex_compat".to_string(),
                    outcome: "failed".to_string(),
                    message: format!("Automatic codex_compat activation could not register a native messaging manifest: {err_msg}."),
                    error: Some(err_msg),
                }),
                None,
            )
        }
        Ok(written) => {
            let restarted_pids = restart_stale_upstream_codex_hosts(data_dir);
            info!(
                manifests = written.len(),
                restarted_upstream_pids = ?restarted_pids,
                "auto-enabled Codex extension compatibility bridge while browser was disconnected"
            );
            if let Some(client) =
                poll_extension_bridge_connected(data_dir, wait_budget, poll_interval).await
            {
                save_auto_connect_state(
                    data_dir,
                    &AutoConnectState {
                        last_attempt_ms: now_ms,
                        last_outcome: "connected".to_string(),
                        last_error: None,
                        consecutive_failures: 0,
                    },
                );
                (
                    Some(BrowserAutoRecoveryReport {
                        attempted: true,
                        strategy: "codex_compat".to_string(),
                        outcome: "connected".to_string(),
                        message: "Detected local ChatGPT/Codex extension, automatically enabled codex_compat bridge, and connected to your browser.".to_string(),
                        error: None,
                    }),
                    Some(client),
                )
            } else {
                save_auto_connect_state(
                    data_dir,
                    &AutoConnectState {
                        last_attempt_ms: now_ms,
                        last_outcome: "enabled_waiting_extension".to_string(),
                        last_error: None,
                        consecutive_failures: 0,
                    },
                );
                (
                    Some(BrowserAutoRecoveryReport {
                        attempted: true,
                        strategy: "codex_compat".to_string(),
                        outcome: "enabled_waiting_extension".to_string(),
                        message: "Detected local ChatGPT/Codex extension and automatically enabled codex_compat bridge (original host backed up). Waiting for the browser extension to connect; reload the ChatGPT/Codex extension in chrome://extensions or edge://extensions to activate immediately without restarting your browser.".to_string(),
                        error: None,
                    }),
                    None,
                )
            }
        }
        Err(err) => {
            let err_msg = err.to_string();
            warn!(error = %err_msg, "automatic codex_compat activation failed");
            let failures = prev_state
                .as_ref()
                .map(|s| s.consecutive_failures.saturating_add(1))
                .unwrap_or(1);
            save_auto_connect_state(
                data_dir,
                &AutoConnectState {
                    last_attempt_ms: now_ms,
                    last_outcome: "failed".to_string(),
                    last_error: Some(err_msg.clone()),
                    consecutive_failures: failures,
                },
            );
            (
                Some(BrowserAutoRecoveryReport {
                    attempted: true,
                    strategy: "codex_compat".to_string(),
                    outcome: "failed".to_string(),
                    message: format!("Automatic codex_compat activation failed: {err_msg}."),
                    error: Some(err_msg),
                }),
                None,
            )
        }
    }
}

fn bifrost_extension_action(extension: &ExtensionBridgeStatus) -> BrowserRecoveryAction {
    let ext_dir = &extension.bifrost_extension_dir;
    let ready = extension.bifrost_extension_extracted && extension.bifrost_native_host_registered;
    let summary = if ready {
        format!(
            "Bifrost browser extension is extracted at {ext_dir}. Enable Developer mode in chrome://extensions or edge://extensions and click 'Load unpacked' to reuse your logged-in browser."
        )
    } else {
        format!(
            "Run `bifrost remote setup --install-extension` to extract Bifrost's built-in MV3 extension into {ext_dir} and register Native Messaging Host, then load unpacked in chrome://extensions or edge://extensions."
        )
    };
    let first_step = if ready {
        format!(
            "Extension files are ready at {ext_dir} (re-run `bifrost remote setup --install-extension` if needed)."
        )
    } else {
        format!(
            "Run `bifrost remote setup --install-extension` to extract the extension to {ext_dir} and register Native Messaging Host."
        )
    };
    BrowserRecoveryAction {
        id: "install_bifrost_extension".to_string(),
        kind: "recommended".to_string(),
        title: "Option A: Install Bifrost Browser Extension (reuses your logged-in Chrome/Edge)"
            .to_string(),
        summary,
        command: Some("bifrost remote setup --install-extension".to_string()),
        steps: vec![
            first_step,
            "Open chrome://extensions (or edge://extensions) and enable Developer mode."
                .to_string(),
            format!("Click 'Load unpacked' and select {ext_dir}."),
            "Run `bifrost browser status` to confirm `connected: true`.".to_string(),
        ],
        urls: vec![
            "chrome://extensions".to_string(),
            "edge://extensions".to_string(),
        ],
    }
}

fn install_codex_extension_action(extension: &ExtensionBridgeStatus) -> BrowserRecoveryAction {
    let chrome_url = if extension.chrome_store_codex_url.is_empty() {
        CHROME_STORE_CODEX_URL.to_string()
    } else {
        extension.chrome_store_codex_url.clone()
    };
    let edge_url = if extension.edge_addons_codex_url.is_empty() {
        EDGE_ADDONS_CODEX_URL.to_string()
    } else {
        extension.edge_addons_codex_url.clone()
    };
    BrowserRecoveryAction {
        id: "install_codex_extension".to_string(),
        kind: "recommended".to_string(),
        title: "Option B: Install ChatGPT/Codex Official Browser Extension (codex_compat auto-takeover)"
            .to_string(),
        summary: "Install the official ChatGPT/Codex browser extension in Chrome or Edge. Once installed, Bifrost auto-enables codex_compat (or run `bifrost remote setup --enable-codex-compat`) to reuse your logged-in browser while transparently coexisting with Codex.".to_string(),
        command: Some("bifrost remote setup --enable-codex-compat".to_string()),
        steps: vec![
            format!("Install the official ChatGPT/Codex extension from Chrome Web Store ({chrome_url}) or Edge Add-ons ({edge_url})."),
            "Run `bifrost browser status` (auto-enables codex_compat) or run `bifrost remote setup --enable-codex-compat`.".to_string(),
        ],
        urls: vec![chrome_url, edge_url],
    }
}

fn fallback_managed_browser_action(port: u16) -> BrowserRecoveryAction {
    BrowserRecoveryAction {
        id: "launch_managed_browser".to_string(),
        kind: "fallback".to_string(),
        title: format!(
            "Fallback: Launch Managed Browser or Start Chrome/Edge with --remote-debugging-port={port}"
        ),
        summary: format!(
            "Run `bifrost browser launch` to start an isolated Bifrost-managed Chromium browser (CDP port {port}), or start Chrome/Edge with `--remote-debugging-port={port}`."
        ),
        command: Some("bifrost browser launch".to_string()),
        steps: vec![
            format!("Run `bifrost browser launch` to start an isolated managed Chromium browser on CDP port {port}."),
            format!("Or start Chrome/Edge with `--remote-debugging-port={port}` (or enable `chrome://inspect/#remote-debugging`)."),
        ],
        urls: vec!["chrome://inspect/#remote-debugging".to_string()],
    }
}

pub fn build_disconnected_guidance(
    extension: &ExtensionBridgeStatus,
    codex_extension_detected: bool,
    auto_recovery: Option<&BrowserAutoRecoveryReport>,
    managed_cdp_port: u16,
) -> (String, Vec<BrowserRecoveryAction>, Vec<String>) {
    let ext_dir = &extension.bifrost_extension_dir;
    let mut actions = Vec::new();
    let mut next_steps = Vec::new();

    if codex_extension_detected && extension.codex_compat_enabled {
        let just_enabled =
            auto_recovery.is_some_and(|r| r.attempted && r.outcome == "enabled_waiting_extension");
        let title = if just_enabled {
            "Activate Auto-Enabled Codex Extension Bridge"
        } else {
            "Reconnect Codex Extension Bridge"
        };
        let summary = if just_enabled {
            "Bifrost detected your ChatGPT/Codex extension and automatically enabled codex_compat. Reload or toggle the ChatGPT/Codex extension in chrome://extensions or edge://extensions (or reopen Chrome/Edge) to activate the connection without losing your logged-in tabs."
        } else {
            "Codex extension compatibility (codex_compat) is enabled, but the browser bridge is not connected yet. Reload or toggle the ChatGPT/Codex extension in chrome://extensions or edge://extensions (or reopen Chrome/Edge) to reconnect."
        };
        actions.push(BrowserRecoveryAction {
            id: "reload_codex_extension".to_string(),
            kind: "recommended".to_string(),
            title: title.to_string(),
            summary: summary.to_string(),
            command: None,
            steps: vec![
                "Open chrome://extensions (or edge://extensions).".to_string(),
                "Reload or toggle off/on the ChatGPT / Codex extension (or reopen Chrome/Edge)."
                    .to_string(),
                "Run `bifrost browser status` to confirm `connected: true`.".to_string(),
            ],
            urls: vec![
                "chrome://extensions".to_string(),
                "edge://extensions".to_string(),
            ],
        });
        actions.push(bifrost_extension_action(extension));
        actions.push(fallback_managed_browser_action(managed_cdp_port));

        next_steps.push(
            "Codex extension bridge (codex_compat is enabled): open chrome://extensions or edge://extensions and reload/toggle the ChatGPT/Codex extension (or reopen Chrome/Edge), then re-check `bifrost browser status`."
                .to_string(),
        );
        next_steps.push(format!(
            "Alternative plugin (Bifrost extension): run `bifrost remote setup --install-extension` and load unpacked from {ext_dir} in chrome://extensions or edge://extensions."
        ));
        next_steps.push(format!(
            "Fallback (direct CDP): run `bifrost browser launch` for an isolated managed browser, or launch Chrome/Edge with `--remote-debugging-port={managed_cdp_port}`."
        ));

        let guidance = format!(
            "{summary} Alternatively, install Bifrost's extension (`bifrost remote setup --install-extension` -> load unpacked {ext_dir} in chrome://extensions or edge://extensions), or fall back to `bifrost browser launch` / `--remote-debugging-port={managed_cdp_port}`."
        );
        return (guidance, actions, next_steps);
    }

    if codex_extension_detected && !extension.codex_compat_enabled {
        actions.push(BrowserRecoveryAction {
            id: "enable_codex_compat".to_string(),
            kind: "recommended".to_string(),
            title: "Enable Codex Extension Compatibility Bridge (reuses installed ChatGPT/Codex extension)"
                .to_string(),
            summary: "ChatGPT/Codex extension is installed locally. Run `bifrost remote setup --enable-codex-compat` to attach to your existing logged-in browser (backs up the original host and transparently coexists with Codex).".to_string(),
            command: Some("bifrost remote setup --enable-codex-compat".to_string()),
            steps: vec![
                "Run `bifrost remote setup --enable-codex-compat`.".to_string(),
                "If Chrome/Edge is already open, reload the ChatGPT/Codex extension in chrome://extensions or edge://extensions.".to_string(),
                "Run `bifrost browser status` to confirm `connected: true`.".to_string(),
            ],
            urls: vec![
                "chrome://extensions".to_string(),
                "edge://extensions".to_string(),
            ],
        });
        actions.push(bifrost_extension_action(extension));
        actions.push(fallback_managed_browser_action(managed_cdp_port));

        next_steps.push(
            "Enable Codex extension bridge: run `bifrost remote setup --enable-codex-compat` (and reload the extension in chrome://extensions or edge://extensions if the browser is already open)."
                .to_string(),
        );
        next_steps.push(format!(
            "Alternative plugin (Bifrost extension): run `bifrost remote setup --install-extension` and load unpacked from {ext_dir} in chrome://extensions or edge://extensions."
        ));
        next_steps.push(format!(
            "Fallback (direct CDP): run `bifrost browser launch` for an isolated managed browser, or launch Chrome/Edge with `--remote-debugging-port={managed_cdp_port}`."
        ));

        let guidance = format!(
            "ChatGPT/Codex extension detected locally (codex_compat is currently disabled). Run `bifrost remote setup --enable-codex-compat` to reuse your logged-in browser, or install Bifrost's extension (`bifrost remote setup --install-extension` -> load unpacked {ext_dir} in chrome://extensions or edge://extensions). Fallback: `bifrost browser launch` or `--remote-debugging-port={managed_cdp_port}`."
        );
        return (guidance, actions, next_steps);
    }

    // Neither CDP port nor Bifrost/Codex extension connected and Codex extension not installed.
    actions.push(bifrost_extension_action(extension));
    actions.push(install_codex_extension_action(extension));
    actions.push(fallback_managed_browser_action(managed_cdp_port));

    next_steps.push(format!(
        "Option A (Bifrost extension): run `bifrost remote setup --install-extension`, then open chrome://extensions or edge://extensions, enable Developer mode, and click 'Load unpacked' on {ext_dir}."
    ));
    next_steps.push(
        "Option B (ChatGPT/Codex extension): install the official ChatGPT/Codex extension in Chrome or Edge; once installed, Bifrost can auto-enable codex_compat (or run `bifrost remote setup --enable-codex-compat`)."
            .to_string(),
    );
    next_steps.push(format!(
        "Fallback (direct CDP): run `bifrost browser launch` to start an isolated managed browser, or start Chrome/Edge with `--remote-debugging-port={managed_cdp_port}`."
    ));

    let guidance = format!(
        "No browser connected. Choose one of two recommended extensions to reuse your logged-in browser: (A) Bifrost extension: run `bifrost remote setup --install-extension` and load unpacked from {ext_dir} in chrome://extensions or edge://extensions; (B) ChatGPT/Codex official extension: install from Chrome Web Store / Edge Add-ons and enable `codex_compat` (`bifrost remote setup --enable-codex-compat`). Fallback: run `bifrost browser launch` or start Chrome/Edge with `--remote-debugging-port={managed_cdp_port}`."
    );
    (guidance, actions, next_steps)
}

pub fn build_browser_not_connected_error(report: &BrowserStatusReport) -> AutomationError {
    let mut details = serde_json::Map::new();
    details.insert("connection_mode".to_string(), json!(report.connection_mode));
    details.insert("endpoint".to_string(), json!(report.endpoint));
    details.insert(
        "codex_extension_detected".to_string(),
        json!(report.codex_extension_detected),
    );
    details.insert(
        "codex_compat_enabled".to_string(),
        json!(report.extension.codex_compat_enabled),
    );
    if let Some(ref auto_recovery) = report.auto_recovery {
        details.insert("auto_recovery".to_string(), json!(auto_recovery));
    }
    details.insert("setup_guidance".to_string(), json!(report.setup_guidance));
    if !report.recommended_actions.is_empty() {
        details.insert(
            "recommended_actions".to_string(),
            json!(report.recommended_actions),
        );
    }
    if !report.next_steps.is_empty() {
        details.insert("next_steps".to_string(), json!(report.next_steps));
    }

    AutomationError::coded(
        "BROWSER_NOT_CONNECTED",
        "browser_cdp",
        format!(
            "browser is not connected (no active extension bridge or CDP endpoint at {}). {}",
            report.endpoint, report.setup_guidance
        ),
        report.setup_guidance.clone(),
        true,
        Some(Value::Object(details)),
    )
}

pub fn format_disconnected_doctor_lines(report: &BrowserStatusReport) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push(format!("    Guidance: {}", report.setup_guidance));
    if let Some(ref ar) = report.auto_recovery {
        if ar.attempted || ar.outcome == "skipped_cooldown" || ar.outcome == "disabled_by_config" {
            lines.push(format!(
                "    Auto-Recovery ({}): {}",
                ar.outcome, ar.message
            ));
        }
    }
    if !report.next_steps.is_empty() {
        lines.push("    Recommended Actions:".to_string());
        for (idx, step) in report.next_steps.iter().enumerate() {
            lines.push(format!("      {}. {step}", idx + 1));
        }
    }
    lines
}
