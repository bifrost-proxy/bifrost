pub mod agent_mcp;
pub mod ax;
pub mod browser;
pub mod computer;
pub mod config;
pub mod error;
pub mod keymap;
pub mod local_host;
#[cfg(test)]
mod observability_tests;
pub mod permissions;
pub mod policy;
pub mod rate_limit;
pub mod repl;
#[cfg(test)]
mod v226_fixes_tests;
#[cfg(test)]
mod v229_fixes_tests;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::browser::{BrowserService, BrowserStatusReport};
use crate::computer::{ComputerBackend, ComputerService};
use crate::config::{AutomationConfig, Result};
use crate::permissions::{open_system_permission_settings, PermissionsReport};
use crate::policy::{
    AbortStatus, AbortSwitch, AppApprovalStore, AppApprovalsSnapshot, ApprovalDecision,
    AutomationScope,
};

pub type SharedAutomationManager = Arc<AutomationManager>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutomationStatusReport {
    pub permissions: PermissionsReport,
    pub browser: BrowserStatusReport,
    pub config: AutomationConfig,
    pub abort: AbortStatus,
    pub should_prompt_onboarding: bool,
    #[serde(default)]
    pub approvals: AppApprovalsSnapshot,
    #[serde(default)]
    pub local_agents: Vec<agent_mcp::AgentMcpStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_helper: Option<computer::CuaHelperStatus>,
}

#[cfg(target_os = "macos")]
fn probe_platform_cua_helper(data_dir: &Path) -> Option<computer::CuaHelperStatus> {
    Some(computer::helper_protocol::probe_cua_helper_status(data_dir))
}

#[cfg(not(target_os = "macos"))]
fn probe_platform_cua_helper(_data_dir: &Path) -> Option<computer::CuaHelperStatus> {
    None
}

pub struct AutomationManager {
    data_dir: PathBuf,
    proxy_port: Option<u16>,
    config: Arc<RwLock<AutomationConfig>>,
    approvals: AppApprovalStore,
    computer: Arc<ComputerService>,
    browser: Arc<BrowserService>,
    repl: repl::ReplManager,
}

impl AutomationManager {
    pub fn new(data_dir: PathBuf, proxy_port: Option<u16>) -> Self {
        let config = Arc::new(RwLock::new(
            AutomationConfig::load(&data_dir).unwrap_or_default(),
        ));
        let abort_switch = AbortSwitch::new();
        let approvals = AppApprovalStore::with_storage(data_dir.join("automation-approvals.json"));
        let computer = Arc::new(
            ComputerService::with_default_backend_and_approvals(
                abort_switch.clone(),
                approvals.clone(),
            )
            .with_data_dir(data_dir.clone()),
        );
        let browser = Arc::new(BrowserService::new(abort_switch.clone()));
        let repl = repl::ReplManager::new(
            data_dir.clone(),
            proxy_port,
            config.clone(),
            abort_switch.clone(),
            computer.clone(),
            browser.clone(),
        );
        Self {
            data_dir,
            proxy_port,
            config,
            approvals,
            computer,
            browser,
            repl,
        }
    }

    pub fn with_computer_backend(
        data_dir: PathBuf,
        proxy_port: Option<u16>,
        backend: Arc<dyn ComputerBackend>,
    ) -> Self {
        let config = Arc::new(RwLock::new(
            AutomationConfig::load(&data_dir).unwrap_or_default(),
        ));
        let abort_switch = AbortSwitch::new();
        let approvals = AppApprovalStore::with_storage(data_dir.join("automation-approvals.json"));
        let computer = Arc::new(
            ComputerService::with_approvals(backend, abort_switch.clone(), approvals.clone())
                .with_data_dir(data_dir.clone()),
        );
        let browser = Arc::new(BrowserService::new(abort_switch.clone()));
        let repl = repl::ReplManager::new(
            data_dir.clone(),
            proxy_port,
            config.clone(),
            abort_switch.clone(),
            computer.clone(),
            browser.clone(),
        );
        Self {
            data_dir,
            proxy_port,
            config,
            approvals,
            computer,
            browser,
            repl,
        }
    }

    /// A persistent admin host owns the Helper across requests, including
    /// permission prompts. One-shot CLI setup uses the standalone grace period.
    pub fn retain_cua_helper(&self) {
        #[cfg(any(target_os = "macos", test))]
        self.computer.retain_helper();
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn has_persistent_state(&self) -> bool {
        self.repl.active_session_count() > 0
            || self.browser.has_persistent_state()
            || self.computer.has_persistent_state()
    }

    pub fn config(&self) -> AutomationConfig {
        self.config.read().clone()
    }

    pub fn update_config(&self, next: AutomationConfig) -> Result<AutomationConfig> {
        next.save(&self.data_dir)?;
        *self.config.write() = next.clone();
        Ok(next)
    }

    pub fn reload_config(&self) -> AutomationConfig {
        let loaded = AutomationConfig::load(&self.data_dir).unwrap_or_default();
        *self.config.write() = loaded.clone();
        loaded
    }

    pub fn abort_status(&self) -> AbortStatus {
        self.computer.abort_status()
    }

    pub fn trigger_abort(&self, reason: impl Into<String>) -> AbortStatus {
        self.computer.trigger_abort(&reason.into());
        self.computer.abort_status()
    }

    pub fn reset_abort(&self) -> AbortStatus {
        self.computer.reset_abort();
        self.computer.abort_status()
    }

    pub fn approvals_snapshot(&self) -> AppApprovalsSnapshot {
        self.approvals.snapshot()
    }

    pub fn set_app_approval(
        &self,
        app_or_bundle: &str,
        decision: ApprovalDecision,
    ) -> AppApprovalsSnapshot {
        self.approvals.set_decision(app_or_bundle, decision);
        self.approvals.snapshot()
    }

    pub fn clear_app_approval(&self, app_or_bundle: &str) -> AppApprovalsSnapshot {
        self.approvals.clear(app_or_bundle);
        self.approvals.snapshot()
    }

    /// Only navigate to the privacy pane. Do not reinstall or request consent.
    pub fn open_permission_pane(&self, permission_id: &str) -> Result<String> {
        let url = permissions::require_permission_settings_url(permission_id)?;
        if std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() != Ok("1") {
            #[cfg(target_os = "macos")]
            permissions::open_macos_settings_url(url)?;
            #[cfg(not(target_os = "macos"))]
            return Err(config::AutomationError::Unsupported(
                "Requires macOS".into(),
            ));
        }
        Ok(url.into())
    }

    pub fn open_permission_settings(&self, permission_id: &str) -> Result<String> {
        self.open_permission_settings_for_target(permission_id, None)
    }

    pub fn open_permission_settings_for_target(
        &self,
        permission_id: &str,
        target: Option<&str>,
    ) -> Result<String> {
        match target.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("local") | Some("carrier") => {
                if !cfg!(target_os = "macos") {
                    return open_system_permission_settings(permission_id);
                }
                if std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1") {
                    return Ok(permissions::require_permission_settings_url(permission_id)?.into());
                }
            }
            Some("helper") => {}
            Some(other) => {
                return Err(config::AutomationError::InvalidArgument(format!(
                    "unknown permission target '{other}' (expected 'local' or 'helper')"
                )))
            }
        }
        computer::helper_install::authorize(&self.data_dir, permission_id)
    }

    pub fn install_local_extension(&self, bifrost_exe: &Path) -> Result<serde_json::Value> {
        let ext_dir = browser::extension::extract_bifrost_extension(&self.data_dir)?;
        let host_dirs = browser::extension::native_messaging_host_dirs();
        let manifests = browser::extension::install_bifrost_native_host_in(
            &self.data_dir,
            bifrost_exe,
            &host_dirs,
        )?;
        Ok(serde_json::json!({
            "extension_id": browser::extension::BIFROST_EXTENSION_ID,
            "extension_dir": ext_dir.display().to_string(),
            "registered_manifests": manifests
                .into_iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>(),
        }))
    }

    pub fn set_codex_compat_bridge(
        &self,
        enable: bool,
        bifrost_exe: &Path,
    ) -> Result<serde_json::Value> {
        let host_dirs = browser::extension::native_messaging_host_dirs();
        if enable {
            let manifests = browser::extension::enable_codex_compat_bridge_in(
                &self.data_dir,
                bifrost_exe,
                &host_dirs,
            )?;
            let restarted_upstream_pids =
                browser::extension::restart_stale_upstream_codex_hosts(&self.data_dir);
            browser::recovery::clear_auto_connect_state(&self.data_dir);
            let mut cfg = self.reload_config();
            if !cfg.browser_use.auto_enable_codex_compat {
                cfg.browser_use.auto_enable_codex_compat = true;
                let _ = self.update_config(cfg);
            }
            Ok(serde_json::json!({
                "enabled": true,
                "registered_manifests": manifests
                    .into_iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>(),
                "restarted_upstream_pids": restarted_upstream_pids,
            }))
        } else {
            let restored =
                browser::extension::restore_codex_native_host_in(&self.data_dir, &host_dirs)?;
            browser::recovery::clear_auto_connect_state(&self.data_dir);
            let mut cfg = self.reload_config();
            if cfg.browser_use.auto_enable_codex_compat {
                cfg.browser_use.auto_enable_codex_compat = false;
                let _ = self.update_config(cfg);
            }
            Ok(serde_json::json!({
                "enabled": false,
                "restored_count": restored,
            }))
        }
    }

    pub fn open_extension_dir(&self) -> Result<String> {
        let ext_dir = browser::extension::extract_bifrost_extension(&self.data_dir)?;
        browser::extension::open_local_path(&ext_dir)
    }

    pub async fn status_report(&self) -> AutomationStatusReport {
        let cfg = self.reload_config();
        let dir = self.data_dir.clone();
        let computer = self.computer.clone();
        let (cua_helper, local_agents, abort) = tokio::task::spawn_blocking(move || {
            (
                probe_platform_cua_helper(&dir),
                agent_mcp::probe_local_agents(),
                computer.abort_status(),
            )
        })
        .await
        .unwrap_or_else(|_| (None, Vec::new(), self.computer.abort_switch.status()));
        let permissions = permissions::permissions_for_helper(cua_helper.as_ref());
        let browser = self.browser.status(&cfg, &self.data_dir).await;
        let needs_computer_perm = cfg.computer_use.enabled
            && permissions.computer_use_supported
            && !permissions.computer_use_ready;
        let needs_browser = cfg.browser_use.enabled && !browser.connected;
        let prompt_suppressed = std::env::var("BIFROST_DISABLE_AUTOMATION_PROMPT")
            .as_deref()
            .is_ok_and(|v| v == "1")
            || std::env::var("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT")
                .as_deref()
                .is_ok_and(|v| v == "1");
        let should_prompt_onboarding = !prompt_suppressed
            && !cfg.onboarding.dismissed
            && (needs_computer_perm || needs_browser);

        AutomationStatusReport {
            permissions,
            browser,
            config: cfg,
            abort,
            should_prompt_onboarding,
            approvals: self.approvals.snapshot(),
            local_agents,
            cua_helper,
        }
    }

    pub fn execute_computer(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
    ) -> Result<Value> {
        let cfg = self.reload_config();
        self.computer.execute_command(op, args, scope, &cfg)
    }

    pub async fn execute_browser(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
    ) -> Result<Value> {
        let cfg = self.reload_config();
        self.browser
            .execute_command(op, args, scope, &cfg, &self.data_dir, self.proxy_port)
            .await
    }

    pub async fn execute_repl(
        &self,
        args: &Value,
        computer_scope: AutomationScope,
        browser_scope: AutomationScope,
    ) -> Result<Value> {
        self.repl
            .execute_repl(args, computer_scope, browser_scope)
            .await
    }

    pub fn repl_docs(
        &self,
        topic: Option<&str>,
        computer_scope: AutomationScope,
        browser_scope: AutomationScope,
    ) -> Value {
        let resolved_topic = topic
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("all");
        serde_json::json!({
            "topic": resolved_topic,
            "computer_scope": computer_scope,
            "browser_scope": browser_scope,
            "api_docs": repl::render_repl_docs(topic, computer_scope, browser_scope),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AutomationError;
    use serde_json::json;
    use tempfile::tempdir;

    static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct ScopedEnvVar {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl ScopedEnvVar {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for ScopedEnvVar {
        fn drop(&mut self) {
            if let Some(prev) = &self.previous {
                std::env::set_var(self.key, prev);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[tokio::test]
    async fn manager_config_abort_and_status_lifecycle() {
        let _guard = ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let mgr = AutomationManager::new(dir.path().to_path_buf(), Some(9900));
        let status = mgr.status_report().await;
        assert!(!status.abort.aborted);
        assert!(status.config.computer_use.enabled);

        {
            let _suppress = ScopedEnvVar::set("BIFROST_DISABLE_AUTOMATION_PROMPT", "1");
            let suppressed = mgr.status_report().await;
            assert!(!suppressed.should_prompt_onboarding);
        }
        {
            let _suppress = ScopedEnvVar::set("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1");
            let suppressed = mgr.status_report().await;
            assert!(!suppressed.should_prompt_onboarding);
        }

        let mut next = mgr.config();
        next.onboarding.dismissed = true;
        mgr.update_config(next).unwrap();
        let status2 = mgr.status_report().await;
        assert!(!status2.should_prompt_onboarding);

        // Reload config after direct modification on disk.
        let mut disk_cfg = AutomationConfig::load(dir.path()).unwrap();
        disk_cfg.computer_use.enabled = false;
        disk_cfg.browser_use.enabled = false;
        disk_cfg.onboarding.dismissed = false;
        disk_cfg.save(dir.path()).unwrap();
        let reloaded = mgr.reload_config();
        assert!(!reloaded.computer_use.enabled);
        assert!(!reloaded.browser_use.enabled);
        let status3 = mgr.status_report().await;
        assert!(!status3.should_prompt_onboarding);

        let aborted = mgr.trigger_abort("manual stop");
        assert!(aborted.aborted);
        let reset = mgr.reset_abort();
        assert!(!reset.aborted);

        let computer_status = mgr
            .execute_computer("status", &json!({}), AutomationScope::Observe)
            .unwrap();
        assert_eq!(computer_status["enabled"], false);
        assert!(matches!(
            mgr.execute_computer("unknown_op", &json!({}), AutomationScope::Control),
            Err(AutomationError::PolicyDenied(_) | AutomationError::InvalidArgument(_))
        ));

        let browser_status = mgr
            .execute_browser("status", &json!({}), AutomationScope::Observe)
            .await
            .unwrap();
        assert_eq!(browser_status["enabled"], false);
        assert!(mgr
            .execute_browser("unknown_op", &json!({}), AutomationScope::Control)
            .await
            .is_err());

        assert_eq!(mgr.data_dir(), dir.path());
        assert!(!mgr.abort_status().aborted);

        {
            let _dry_lock = permissions::DRY_RUN_OPEN_LOCK.lock();
            let _dry = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
            let url = mgr.open_permission_settings("accessibility").unwrap();
            assert!(url.contains("Privacy_Accessibility"));
            let sr = mgr.open_permission_settings("screen_recording").unwrap();
            assert!(sr.contains("Privacy_ScreenCapture"));
            let auto = mgr
                .open_permission_settings_for_target("automation", Some("local"))
                .unwrap();
            assert!(auto.contains("Privacy_Automation"));
            let carrier = mgr
                .open_permission_settings_for_target("automation", Some("carrier"))
                .unwrap();
            assert!(carrier.contains("Privacy_Automation"));
            assert!(matches!(
                mgr.open_permission_settings("invalid_perm_id"),
                Err(AutomationError::InvalidArgument(_))
            ));
            assert!(matches!(
                mgr.open_permission_settings_for_target("automation", Some("helper")),
                Err(AutomationError::NotFound(_))
            ));
            assert!(matches!(
                mgr.open_permission_settings_for_target("automation", Some("bogus")),
                Err(AutomationError::InvalidArgument(_))
            ));
        }

        let custom = AutomationManager::with_computer_backend(
            dir.path().to_path_buf(),
            None,
            computer::default_computer_backend(),
        );
        assert_eq!(custom.data_dir(), dir.path());
    }

    #[tokio::test]
    async fn manager_extension_install_codex_compat_and_open_dir_are_isolated() {
        let _guard = ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let native_hosts = dir.path().join("native-hosts");
        std::fs::create_dir_all(&native_hosts).unwrap();

        let _native_guard = ScopedEnvVar::set(
            "BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE",
            native_hosts.as_os_str(),
        );
        let _dry_lock = permissions::DRY_RUN_OPEN_LOCK.lock();
        let _dry_guard = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");

        let mgr = AutomationManager::new(dir.path().to_path_buf(), Some(18888));
        let fake_exe = dir.path().join("bifrost-test-bin");
        std::fs::write(&fake_exe, b"stub").unwrap();

        let installed = mgr.install_local_extension(&fake_exe).unwrap();
        assert_eq!(
            installed["extension_id"],
            browser::extension::BIFROST_EXTENSION_ID
        );
        assert!(installed["extension_dir"]
            .as_str()
            .unwrap()
            .ends_with("browser-extension"));
        let manifests = installed["registered_manifests"].as_array().unwrap();
        assert!(!manifests.is_empty());
        for m in manifests {
            assert!(Path::new(m.as_str().unwrap()).exists());
        }

        let compat_on = mgr.set_codex_compat_bridge(true, &fake_exe).unwrap();
        assert_eq!(compat_on["enabled"], true);
        assert!(!compat_on["registered_manifests"]
            .as_array()
            .unwrap()
            .is_empty());

        let compat_off = mgr.set_codex_compat_bridge(false, &fake_exe).unwrap();
        assert_eq!(compat_off["enabled"], false);
        assert!(compat_off["restored_count"].is_number());

        let opened = mgr.open_extension_dir().unwrap();
        assert!(opened.ends_with("browser-extension"));
    }

    #[tokio::test]
    async fn manager_persists_app_approvals_and_reports_in_status() {
        let dir = tempdir().unwrap();
        let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
        assert_eq!(mgr.approvals_snapshot(), AppApprovalsSnapshot::default());

        let s1 = mgr.set_app_approval("com.apple.Notes", ApprovalDecision::Always);
        assert_eq!(s1.always, vec!["com.apple.notes"]);
        let s2 = mgr.set_app_approval("Safari", ApprovalDecision::Session);
        assert_eq!(s2.session, vec!["safari"]);
        let s3 = mgr.set_app_approval("Terminal", ApprovalDecision::Deny);
        assert_eq!(s3.denied, vec!["terminal"]);

        let report = mgr.status_report().await;
        assert_eq!(report.approvals.always, vec!["com.apple.notes"]);
        assert_eq!(report.approvals.session, vec!["safari"]);
        assert_eq!(report.approvals.denied, vec!["terminal"]);

        // Re-instantiating manager against same data_dir reloads persistent always/denied decisions.
        let reloaded = AutomationManager::new(dir.path().to_path_buf(), None);
        let snap = reloaded.approvals_snapshot();
        assert_eq!(snap.always, vec!["com.apple.notes"]);
        assert!(snap.session.is_empty());
        assert_eq!(snap.denied, vec!["terminal"]);

        let cleared = reloaded.clear_app_approval("Terminal");
        assert!(cleared.denied.is_empty());
        assert_eq!(cleared.always, vec!["com.apple.notes"]);
    }

    #[tokio::test]
    async fn open_permission_settings_targets_one_helper_without_local_consent() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::sync::Mutex;

        let _guard = ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_bg = seen.clone();
        let token = "mgr-helper-test-tok".to_string();
        let tok_bg = token.clone();

        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: computer::helper_protocol::HelperRpcRequest =
                    serde_json::from_str(line.trim()).unwrap();
                assert_eq!(req.token, tok_bg);
                let perm = req
                    .params
                    .get("permission_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                seen_bg.lock().unwrap().push((req.method.clone(), perm));
                let resp = computer::helper_protocol::HelperRpcResponse::ok(json!({
                    "accessibility_trusted": true,
                    "screen_recording_granted": true,
                    "automation_permission": "granted",
                }));
                let mut out = serde_json::to_string(&resp).unwrap();
                out.push('\n');
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            }
        });

        computer::helper_protocol::write_cua_helper_endpoint(
            dir.path(),
            &computer::CuaHelperEndpoint {
                port,
                token,
                pid: 4321,
                bundle_id: computer::helper_protocol::CUA_HELPER_BUNDLE_ID.to_string(),
                protocol_version: computer::CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: false,
                automation_permission: permissions::PermissionState::Unknown,
            },
        )
        .unwrap();

        let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
        let _dry_lock = permissions::DRY_RUN_OPEN_LOCK.lock();
        let _dry = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
        let url = mgr
            .open_permission_settings_for_target("accessibility", Some("helper"))
            .unwrap();
        assert!(url.contains("Privacy_Accessibility"));
        server.join().unwrap();
        let recorded = seen.lock().unwrap();
        assert_eq!(
            *recorded,
            vec![("permissions.open".into(), "accessibility".into())]
        );
    }
}
