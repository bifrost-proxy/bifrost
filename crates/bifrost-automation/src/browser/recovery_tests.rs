use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::json;
use tempfile::tempdir;

use crate::browser::cdp_observability::build_compact_browser_status;
use crate::browser::discovery::detect_codex_extension_host;
use crate::browser::extension::{
    codex_backup_file_path, extract_bifrost_extension, find_stale_upstream_codex_host_pids,
    install_bifrost_native_host_in_with_registry, read_native_message, run_browser_host_with_io,
    write_native_message, BridgeProtocolMode, ExtensionBridgeStatus, CODEX_EXTENSION_IDS,
    CODEX_NATIVE_HOST_NAME,
};
use crate::browser::recovery::{
    attempt_codex_compat_auto_recovery, auto_connect_cooldown_ms, auto_connect_state_path,
    build_browser_not_connected_error, build_disconnected_guidance, clear_auto_connect_state,
    format_disconnected_doctor_lines, is_auto_codex_compat_env_disabled, load_auto_connect_state,
    remaining_cooldown_ms, save_auto_connect_state, should_skip_real_home_in_test_harness,
    AutoConnectState, BrowserAutoRecoveryReport, AUTO_CONNECT_BASE_COOLDOWN_MS,
    AUTO_CONNECT_MAX_COOLDOWN_MS, DISABLE_AUTO_CODEX_COMPAT_ENV,
};
use crate::browser::BrowserService;
use crate::config::AutomationConfig;
use crate::policy::{AbortSwitch, AutomationScope};
use crate::AutomationManager;

fn disconnected_test_config() -> AutomationConfig {
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.managed_cdp_port = 1;
    cfg
}

static ENV_GUARD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, val: impl AsRef<std::ffi::OsStr>) -> Self {
        let prev = std::env::var_os(key);
        std::env::set_var(key, val);
        Self { key, prev }
    }

    fn unset(key: &'static str) -> Self {
        let prev = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        if let Some(prev) = &self.prev {
            std::env::set_var(self.key, prev);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

#[test]
fn auto_connect_state_roundtrip_cooldown_backoff_and_clear() {
    let dir = tempdir().unwrap();
    assert!(load_auto_connect_state(dir.path()).is_none());

    assert_eq!(auto_connect_cooldown_ms(0), AUTO_CONNECT_BASE_COOLDOWN_MS);
    assert_eq!(auto_connect_cooldown_ms(1), AUTO_CONNECT_BASE_COOLDOWN_MS);
    assert_eq!(
        auto_connect_cooldown_ms(2),
        AUTO_CONNECT_BASE_COOLDOWN_MS * 2
    );
    assert_eq!(
        auto_connect_cooldown_ms(3),
        AUTO_CONNECT_BASE_COOLDOWN_MS * 4
    );
    assert_eq!(auto_connect_cooldown_ms(10), AUTO_CONNECT_MAX_COOLDOWN_MS);

    let state = AutoConnectState {
        last_attempt_ms: 100_000,
        last_outcome: "failed".to_string(),
        last_error: Some("boom".to_string()),
        consecutive_failures: 2,
    };
    save_auto_connect_state(dir.path(), &state);
    assert!(auto_connect_state_path(dir.path()).is_file());
    let loaded = load_auto_connect_state(dir.path()).unwrap();
    assert_eq!(loaded, state);

    // Cooldown for 2 failures is 60_000 ms.
    assert_eq!(remaining_cooldown_ms(&loaded, 110_000), Some(50_000));
    assert_eq!(remaining_cooldown_ms(&loaded, 160_000), None);
    // Clock skew (now < last_attempt_ms) does not lock out forever.
    assert_eq!(remaining_cooldown_ms(&loaded, 50_000), None);
    // Zero timestamp has no cooldown.
    let zero = AutoConnectState::default();
    assert_eq!(remaining_cooldown_ms(&zero, 50_000), None);

    clear_auto_connect_state(dir.path());
    assert!(load_auto_connect_state(dir.path()).is_none());
}

#[tokio::test]
async fn codex_compat_auto_enables_and_connects_when_bridge_comes_online() {
    let dir = tempdir().unwrap();
    let browser_root = dir.path().join("chrome-root");
    let host_dir = browser_root.join("NativeMessagingHosts");
    std::fs::create_dir_all(&host_dir).unwrap();
    let codex_ext_dir = browser_root
        .join("Default/Extensions")
        .join(CODEX_EXTENSION_IDS[0]);
    std::fs::create_dir_all(&codex_ext_dir).unwrap();

    // Seed an existing upstream Codex host manifest to confirm backup & preservation.
    let codex_manifest = host_dir.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
    std::fs::write(
        &codex_manifest,
        r#"{"name":"com.openai.codexextension","path":"/nonexistent/test-codex-upstream-host-stub"}"#,
    )
    .unwrap();

    // Spawn a simulated CodexCompat native host shortly after status probing starts,
    // mimicking Chrome's Codex extension connecting after manifest registration.
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();

    struct ChanReader {
        rx: mpsc::Receiver<Vec<u8>>,
        buf: Vec<u8>,
        pos: usize,
    }
    impl std::io::Read for ChanReader {
        fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
            while self.pos >= self.buf.len() {
                match self.rx.recv() {
                    Ok(chunk) => {
                        self.buf = chunk;
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let n = (self.buf.len() - self.pos).min(dst.len());
            dst[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    struct ChanWriter(mpsc::Sender<Vec<u8>>);
    impl std::io::Write for ChanWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .send(buf.to_vec())
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "closed"))?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let data_dir_for_host = dir.path().to_path_buf();
    let host_task = tokio::spawn(async move {
        // Wait until auto-recovery actually writes the codex_compat backup & manifest
        // so slow TCP ECONNREFUSED probes on Windows never race ahead of auto-recovery.
        let backup_path = codex_backup_file_path(&data_dir_for_host);
        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !backup_path.is_file() && tokio::time::Instant::now() < wait_deadline {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let _ = run_browser_host_with_io(
            &data_dir_for_host,
            BridgeProtocolMode::CodexCompat,
            ChanReader {
                rx: in_rx,
                buf: Vec::new(),
                pos: 0,
            },
            ChanWriter(out_tx),
            Duration::from_secs(5),
        )
        .await;
    });

    let ext_responder = std::thread::spawn(move || {
        let mut r = ChanReader {
            rx: out_rx,
            buf: Vec::new(),
            pos: 0,
        };
        let mut w = ChanWriter(in_tx);
        while let Ok(Some(req)) = read_native_message(&mut r) {
            let id = req.get("id").cloned().unwrap_or(json!("0"));
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let result = match method {
                "ping" => json!({"ok": true}),
                "getUserTabs" => json!({
                    "tabs": [{"tabId": 7, "title": "Logged-In App", "url": "https://app.example.com"}]
                }),
                _ => json!({}),
            };
            let _ = write_native_message(
                &mut w,
                &json!({"jsonrpc": "2.0", "id": id, "result": result}),
            );
        }
    });

    let host_dirs = vec![("chrome".to_string(), host_dir.clone())];
    let fake_exe = dir.path().join("bifrost-fake");
    let cfg = disconnected_test_config();
    let service = BrowserService::new(AbortSwitch::new());

    let report = service
        .status_with_recovery_env(
            &cfg,
            dir.path(),
            None,
            vec![],
            &host_dirs,
            None,
            &fake_exe,
            true,
            Duration::from_millis(3_000),
            Duration::from_millis(40),
        )
        .await;

    assert!(report.connected, "expected auto-recovery to connect bridge");
    assert_eq!(report.connection_mode, "codex_extension");
    assert_eq!(report.endpoint, "extension://codex_extension");
    assert_eq!(report.open_tabs, 1);
    assert!(report.codex_extension_detected);
    assert!(report.extension.codex_compat_enabled);
    assert!(report.extension.codex_backup_exists);
    assert!(report.recommended_actions.is_empty());
    assert!(report.next_steps.is_empty());

    let ar = report.auto_recovery.as_ref().expect("auto_recovery report");
    assert!(ar.attempted);
    assert_eq!(ar.strategy, "codex_compat");
    assert_eq!(ar.outcome, "connected");

    // Compact status surfaces the auto_recovery event when connected via self-healing.
    let compact = build_compact_browser_status(&report, &[], false, false).unwrap();
    assert_eq!(compact["connected"], true);
    assert_eq!(compact["auto_recovery"]["outcome"], "connected");

    // Shut down mock host cleanly.
    host_task.abort();
    let _ = host_task.await;
    drop(ext_responder);
}

#[tokio::test]
async fn codex_compat_auto_enable_waiting_idempotency_and_failure_cooldown() {
    let dir = tempdir().unwrap();
    let browser_root = dir.path().join("chrome-root");
    let host_dir = browser_root.join("NativeMessagingHosts");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::create_dir_all(
        browser_root
            .join("Default/Extensions")
            .join(CODEX_EXTENSION_IDS[0]),
    )
    .unwrap();

    let host_dirs = vec![("chrome".to_string(), host_dir.clone())];
    let fake_exe = dir.path().join("bifrost-fake");
    let cfg = disconnected_test_config();
    let service = BrowserService::new(AbortSwitch::new());

    // 1st call: codex extension detected & compat disabled -> auto-enables and waits briefly,
    // then returns enabled_waiting_extension with reload guidance.
    let r1 = service
        .status_with_recovery_env(
            &cfg,
            dir.path(),
            None,
            vec![],
            &host_dirs,
            None,
            &fake_exe,
            true,
            Duration::from_millis(20),
            Duration::from_millis(20),
        )
        .await;
    assert!(!r1.connected);
    assert!(r1.codex_extension_detected);
    assert!(r1.extension.codex_compat_enabled);
    let ar1 = r1.auto_recovery.as_ref().unwrap();
    assert!(ar1.attempted);
    assert_eq!(ar1.outcome, "enabled_waiting_extension");
    assert_eq!(r1.recommended_actions[0].id, "reload_codex_extension");
    assert!(r1
        .recommended_actions
        .iter()
        .any(|a| a.id == "install_bifrost_extension"));
    assert!(r1
        .recommended_actions
        .iter()
        .any(|a| a.id == "launch_managed_browser"));
    assert!(!r1.next_steps.is_empty());

    // Doctor lines include Guidance, Auto-Recovery, and numbered Recommended Actions.
    let doc_lines = format_disconnected_doctor_lines(&r1);
    let doc_text = doc_lines.join("\n");
    assert!(doc_text.contains("Guidance:"));
    assert!(doc_text.contains("Auto-Recovery (enabled_waiting_extension):"));
    assert!(doc_text.contains("Recommended Actions:"));

    // 2nd call: idempotent! Already enabled -> does not re-enable.
    let r2 = service
        .status_with_recovery_env(
            &cfg,
            dir.path(),
            None,
            vec![],
            &host_dirs,
            None,
            &fake_exe,
            true,
            Duration::from_millis(20),
            Duration::from_millis(20),
        )
        .await;
    assert!(!r2.connected);
    let ar2 = r2.auto_recovery.as_ref().unwrap();
    assert!(!ar2.attempted);
    assert_eq!(ar2.outcome, "already_enabled_waiting_extension");

    // 3rd scenario: failure cooldown prevents repeated retry loops when no writable dir exists.
    let fail_dir = tempdir().unwrap();
    let missing_parent = fail_dir
        .path()
        .join("nonexistent-browser/NativeMessagingHosts");
    let fail_host_dirs = vec![("chrome".to_string(), missing_parent)];
    let dummy_ext = ExtensionBridgeStatus {
        bifrost_extension_id: "id".into(),
        bifrost_extension_dir: fail_dir
            .path()
            .join("browser-extension")
            .display()
            .to_string(),
        bifrost_extension_extracted: false,
        bifrost_native_host_registered: false,
        codex_extension_installed: true,
        codex_compat_enabled: false,
        codex_backup_exists: false,
        bridge_connected: false,
        bridge_mode: None,
        host_version: None,
        expected_host_version: None,
        host_version_mismatch: false,
        host_version_warning: None,
        recommended_action: String::new(),
        chrome_store_codex_url: String::new(),
        edge_addons_codex_url: String::new(),
    };

    let (first_fail, _) = attempt_codex_compat_auto_recovery(
        &cfg,
        fail_dir.path(),
        None,
        true,
        &dummy_ext,
        &fail_host_dirs,
        None,
        &fake_exe,
        true,
        Duration::from_millis(10),
        Duration::from_millis(10),
    )
    .await;
    let first_fail = first_fail.unwrap();
    assert!(first_fail.attempted);
    assert_eq!(first_fail.outcome, "failed");
    assert!(first_fail.error.is_some());

    // Immediate retry must be skipped due to cooldown.
    let (second_fail, _) = attempt_codex_compat_auto_recovery(
        &cfg,
        fail_dir.path(),
        None,
        true,
        &dummy_ext,
        &fail_host_dirs,
        None,
        &fake_exe,
        true,
        Duration::from_millis(10),
        Duration::from_millis(10),
    )
    .await;
    let second_fail = second_fail.unwrap();
    assert!(!second_fail.attempted);
    assert_eq!(second_fail.outcome, "skipped_cooldown");

    // 4th scenario: error during write_host_launcher_script (data_dir is a regular file).
    let blocked_file = fail_dir.path().join("blocked-data-file");
    std::fs::write(&blocked_file, b"not a dir").unwrap();
    let (err_fail, _) = attempt_codex_compat_auto_recovery(
        &cfg,
        &blocked_file,
        None,
        true,
        &dummy_ext,
        &host_dirs,
        None,
        &fake_exe,
        true,
        Duration::from_millis(10),
        Duration::from_millis(10),
    )
    .await;
    let err_fail = err_fail.unwrap();
    assert!(err_fail.attempted);
    assert_eq!(err_fail.outcome, "failed");
}

#[tokio::test]
async fn safety_boundaries_opt_out_explicit_endpoint_env_and_test_harness_guard() {
    let _lock = ENV_GUARD_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let browser_root = dir.path().join("chrome-root");
    let host_dir = browser_root.join("NativeMessagingHosts");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::create_dir_all(
        browser_root
            .join("Default/Extensions")
            .join(CODEX_EXTENSION_IDS[0]),
    )
    .unwrap();
    let host_dirs = vec![("chrome".to_string(), host_dir.clone())];
    let fake_exe = dir.path().join("bifrost-fake");
    let service = BrowserService::new(AbortSwitch::new());

    // 1. auto_enable_codex_compat = false respects user opt-out.
    let mut cfg_opt_out = disconnected_test_config();
    cfg_opt_out.browser_use.auto_enable_codex_compat = false;
    let r_opt_out = service
        .status_with_recovery_env(
            &cfg_opt_out,
            dir.path(),
            None,
            vec![],
            &host_dirs,
            None,
            &fake_exe,
            true,
            Duration::from_millis(10),
            Duration::from_millis(10),
        )
        .await;
    assert!(!r_opt_out.extension.codex_compat_enabled);
    assert_eq!(
        r_opt_out.auto_recovery.as_ref().unwrap().outcome,
        "disabled_by_config"
    );
    assert_eq!(r_opt_out.recommended_actions[0].id, "enable_codex_compat");
    assert!(r_opt_out
        .setup_guidance
        .contains("bifrost remote setup --enable-codex-compat"));

    // 2. Explicit endpoint override skips auto-recovery.
    let cfg_default = disconnected_test_config();
    let r_override = service
        .status_with_recovery_env(
            &cfg_default,
            dir.path(),
            Some("http://127.0.0.1:1"),
            vec![],
            &host_dirs,
            None,
            &fake_exe,
            true,
            Duration::from_millis(10),
            Duration::from_millis(10),
        )
        .await;
    assert!(r_override.auto_recovery.is_none());
    assert!(!r_override.extension.codex_compat_enabled);

    // 3. Env var opt-out.
    {
        let _env = EnvGuard::set(DISABLE_AUTO_CODEX_COMPAT_ENV, "1");
        assert!(is_auto_codex_compat_env_disabled());
        let r_env = service
            .status_with_recovery_env(
                &cfg_default,
                dir.path(),
                None,
                vec![],
                &host_dirs,
                None,
                &fake_exe,
                true,
                Duration::from_millis(10),
                Duration::from_millis(10),
            )
            .await;
        assert_eq!(
            r_env.auto_recovery.as_ref().unwrap().outcome,
            "disabled_by_config"
        );
        assert!(!r_env.extension.codex_compat_enabled);
    }

    // 4. Test harness guard: cargo test binary without BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE
    // skips writing real $HOME manifests.
    {
        let _unset_override = EnvGuard::unset("BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE");
        let cur_exe = std::env::current_exe().unwrap();
        assert!(should_skip_real_home_in_test_harness(&cur_exe));
        let r_guard = service
            .status_with_recovery_env(
                &cfg_default,
                dir.path(),
                None,
                vec![],
                &host_dirs,
                None,
                &cur_exe,
                false,
                Duration::from_millis(10),
                Duration::from_millis(10),
            )
            .await;
        assert!(r_guard.auto_recovery.is_none());
        assert!(!r_guard.extension.codex_compat_enabled);
    }

    // 5. AutomationManager::set_codex_compat_bridge(false) persists opt-out; (true) re-enables.
    {
        let _override_env = EnvGuard::set("BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE", &host_dir);
        assert!(!detect_codex_extension_host());
        let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
        assert!(mgr.config().browser_use.auto_enable_codex_compat);

        mgr.set_codex_compat_bridge(true, &fake_exe).unwrap();
        assert!(detect_codex_extension_host());
        assert!(mgr.config().browser_use.auto_enable_codex_compat);

        mgr.set_codex_compat_bridge(false, &fake_exe).unwrap();
        assert!(!mgr.config().browser_use.auto_enable_codex_compat);
        assert!(
            !AutomationConfig::load(dir.path())
                .unwrap()
                .browser_use
                .auto_enable_codex_compat
        );

        mgr.set_codex_compat_bridge(true, &fake_exe).unwrap();
        assert!(mgr.config().browser_use.auto_enable_codex_compat);
    }
}

#[tokio::test]
async fn disconnected_without_extensions_returns_dual_plugin_and_cdp_fallback_guidance() {
    let _lock = ENV_GUARD_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let browser_root = dir.path().join("chrome-root");
    let host_dir = browser_root.join("NativeMessagingHosts");
    std::fs::create_dir_all(&host_dir).unwrap();
    let _override_env = EnvGuard::set("BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE", &host_dir);

    let host_dirs = vec![("chrome".to_string(), host_dir.clone())];
    let fake_exe = dir.path().join("bifrost-fake");
    let cfg = disconnected_test_config();
    let service = BrowserService::new(AbortSwitch::new());

    // Branch A: neither Bifrost extension extracted nor Codex extension installed.
    let report = service
        .status_with_recovery_env(
            &cfg,
            dir.path(),
            None,
            vec![],
            &host_dirs,
            None,
            &fake_exe,
            true,
            Duration::from_millis(10),
            Duration::from_millis(10),
        )
        .await;
    assert!(!report.connected);
    assert!(!report.codex_extension_detected);
    assert!(report.auto_recovery.is_none());
    assert_eq!(report.recommended_actions.len(), 3);
    assert_eq!(
        report.recommended_actions[0].id,
        "install_bifrost_extension"
    );
    assert_eq!(report.recommended_actions[0].kind, "recommended");
    assert_eq!(
        report.recommended_actions[0].command.as_deref(),
        Some("bifrost remote setup --install-extension")
    );
    assert!(report.recommended_actions[0]
        .urls
        .contains(&"chrome://extensions".to_string()));
    assert!(report.recommended_actions[0]
        .urls
        .contains(&"edge://extensions".to_string()));

    assert_eq!(report.recommended_actions[1].id, "install_codex_extension");
    assert_eq!(report.recommended_actions[1].kind, "recommended");
    assert!(report.recommended_actions[1]
        .summary
        .contains("codex_compat"));
    assert_eq!(report.recommended_actions[1].urls.len(), 2);

    assert_eq!(report.recommended_actions[2].id, "launch_managed_browser");
    assert_eq!(report.recommended_actions[2].kind, "fallback");
    assert_eq!(
        report.recommended_actions[2].command.as_deref(),
        Some("bifrost browser launch")
    );
    assert!(report.recommended_actions[2]
        .summary
        .contains("--remote-debugging-port=1"));

    assert_eq!(report.next_steps.len(), 3);
    assert!(report
        .setup_guidance
        .contains("bifrost remote setup --install-extension"));
    assert!(report.setup_guidance.contains("codex_compat"));
    assert!(report.setup_guidance.contains("bifrost browser launch"));
    assert!(report.setup_guidance.contains("--remote-debugging-port=1"));

    // Compact status includes structured fields when disconnected.
    let compact = build_compact_browser_status(&report, &[], false, false).unwrap();
    assert_eq!(compact["connected"], false);
    assert_eq!(compact["codex_extension_detected"], false);
    assert_eq!(compact["codex_compat_enabled"], false);
    assert_eq!(compact["recommended_actions"].as_array().unwrap().len(), 3);
    assert_eq!(compact["next_steps"].as_array().unwrap().len(), 3);

    // Branch B: Bifrost extension extracted + registered -> Option A copy updates accordingly.
    extract_bifrost_extension(dir.path()).unwrap();
    install_bifrost_native_host_in_with_registry(dir.path(), &fake_exe, &host_dirs, None).unwrap();
    let report_ready = service
        .status_with_recovery_env(
            &cfg,
            dir.path(),
            None,
            vec![],
            &host_dirs,
            None,
            &fake_exe,
            true,
            Duration::from_millis(10),
            Duration::from_millis(10),
        )
        .await;
    assert!(report_ready.recommended_actions[0]
        .summary
        .contains("is extracted at"));
    assert!(report_ready.recommended_actions[0].steps[0].contains("Extension files are ready"));

    // Structured error on BROWSER_NOT_CONNECTED preserves all recovery details and maps to HTTP 502.
    let structured_err = build_browser_not_connected_error(&report);
    assert_eq!(structured_err.error_code(), "BROWSER_NOT_CONNECTED");
    assert_eq!(structured_err.http_status_code(), 502);
    let s = structured_err.to_structured();
    let details = s.details.as_ref().unwrap();
    assert_eq!(details["recommended_actions"].as_array().unwrap().len(), 3);
    assert_eq!(details["next_steps"].as_array().unwrap().len(), 3);

    // Executing `browser tabs` when disconnected returns BROWSER_NOT_CONNECTED directly.
    let mut isolated_cfg = AutomationConfig::default();
    isolated_cfg.browser_use.managed_cdp_port = 1; // unreachable loopback port
    let err = service
        .execute_command(
            "tabs",
            &json!({}),
            AutomationScope::Observe,
            &isolated_cfg,
            dir.path(),
            None,
        )
        .await
        .expect_err("tabs must return BROWSER_NOT_CONNECTED when disconnected");
    assert_eq!(err.error_code(), "BROWSER_NOT_CONNECTED");
    let err_details = err.to_structured().details.unwrap();
    assert_eq!(
        err_details["recommended_actions"].as_array().unwrap().len(),
        3
    );

    // Direct call to build_disconnected_guidance with empty store URLs falls back to canonical constants.
    let mut ext_empty_urls = report.extension.clone();
    ext_empty_urls.chrome_store_codex_url.clear();
    ext_empty_urls.edge_addons_codex_url.clear();
    let (g9222, fallback_url_actions, _) =
        build_disconnected_guidance(&ext_empty_urls, false, None, 9222);
    assert!(g9222.contains("--remote-debugging-port=9222"));
    assert!(fallback_url_actions[1].urls[0].contains("chromewebstore.google.com"));
    assert!(fallback_url_actions[1].urls[1].contains("microsoftedge.microsoft.com"));
    assert!(fallback_url_actions[2]
        .title
        .contains("--remote-debugging-port=9222"));

    // Verify BrowserAutoRecoveryReport serde roundtrip.
    let ar_sample = BrowserAutoRecoveryReport {
        attempted: true,
        strategy: "codex_compat".into(),
        outcome: "connected".into(),
        message: "ok".into(),
        error: None,
    };
    let roundtrip: BrowserAutoRecoveryReport =
        serde_json::from_value(serde_json::to_value(&ar_sample).unwrap()).unwrap();
    assert_eq!(roundtrip, ar_sample);
    let _ = PathBuf::from(dir.path());
}

#[tokio::test]
async fn repl_propagates_browser_not_connected_with_structured_recovery_details() {
    let _lock = ENV_GUARD_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let host_dir = dir.path().join("chrome-root/NativeMessagingHosts");
    std::fs::create_dir_all(&host_dir).unwrap();
    let _override_env = EnvGuard::set("BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE", &host_dir);

    let mut cfg = disconnected_test_config();
    cfg.browser_use.auto_enable_codex_compat = true;
    cfg.save(dir.path()).unwrap();

    let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
    let err = mgr
        .execute_repl(
            &json!({ "session_id": "disc-repl", "code": "browser.tabs();" }),
            AutomationScope::Observe,
            AutomationScope::Observe,
        )
        .await
        .expect_err("disconnected browser.tabs() in REPL should fail with structured error");
    assert_eq!(err.error_code(), "BROWSER_NOT_CONNECTED");
    let structured = err.to_structured();
    let details = structured.details.as_ref().expect("details present");
    assert_eq!(details["recommended_actions"].as_array().unwrap().len(), 3);
    assert_eq!(details["next_steps"].as_array().unwrap().len(), 3);
    assert_eq!(
        details["recommended_actions"][0]["id"],
        "install_bifrost_extension"
    );
    assert_eq!(
        details["recommended_actions"][1]["id"],
        "install_codex_extension"
    );
    assert_eq!(
        details["recommended_actions"][2]["id"],
        "launch_managed_browser"
    );
}

#[test]
fn stale_upstream_host_matcher_never_matches_unrelated_host_flags() {
    let ps_output = "
        101 1 /Applications/Bifrost.app/Contents/Resources/resources/bin/bifrost start --host 127.0.0.1 --port 9900
        102 1 /usr/bin/curl http://localhost:9900/health
        103 1 /Users/test/bin/app --config /var/data/host
        104 1 /Applications/ChatGPT.app/host
        105 1 /Applications/ChatGPT.app/host --stdio
        106 1 /other/path/ChatGPT for Chrome --flag
        107 1 /Applications/ChatGPT.app/host-extra /Applications/ChatGPT.app/host
    ";
    // Generic basename like `host` only matches the exact full path, never `--host` or `localhost`.
    let pids_generic =
        find_stale_upstream_codex_host_pids(ps_output, "/Applications/ChatGPT.app/host", 999);
    assert_eq!(pids_generic, vec![104, 105, 107]);

    // Specific basename like `ChatGPT for Chrome` still matches relocated executable paths.
    let pids_named = find_stale_upstream_codex_host_pids(
        ps_output,
        "/Users/test/.codex/ChatGPT for Chrome",
        999,
    );
    assert_eq!(pids_named, vec![106]);
}
