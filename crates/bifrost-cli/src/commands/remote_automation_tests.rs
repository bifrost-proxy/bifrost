use super::*;
use bifrost_automation::browser::discovery::InstalledBrowser;
use bifrost_automation::config::AutomationConfig;
use bifrost_automation::permissions::{PermissionItem, PermissionState};
use tempfile::tempdir;

use crate::TEST_ENV_LOCK as CLI_ENV_LOCK;

pub(super) struct ScopedEnvVar {
    key: &'static str,
    previous: Option<std::ffi::OsString>,
}

impl ScopedEnvVar {
    pub(super) fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }

    pub(super) fn unset(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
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
async fn handle_remote_doctor_and_setup_cover_all_flags_isolated() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let native_hosts = dir.path().join("native-messaging-hosts");
    std::fs::create_dir_all(&native_hosts).unwrap();

    let _native_override = ScopedEnvVar::set(
        "BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE",
        native_hosts.as_os_str(),
    );
    let _dry_open = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");

    // Exercise handle_remote_doctor_in in both json and text modes.
    handle_remote_doctor_in(dir.path(), &RemoteDoctorArgs { json: true })
        .await
        .expect("doctor json");
    handle_remote_doctor_in(dir.path(), &RemoteDoctorArgs { json: false })
        .await
        .expect("doctor text");

    // Exercise handle_remote_setup_in with --install-extension, --enable-codex-compat, --dismiss, --open, --json.
    handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            open: true,
            install_extension: true,
            enable_codex_compat: true,
            dismiss: true,
            json: true,
            ..Default::default()
        },
    )
    .await
    .expect("setup install + codex compat + dismiss");

    let cfg = AutomationConfig::load(dir.path()).unwrap();
    assert!(cfg.onboarding.dismissed);
    assert!(dir.path().join("browser-extension").exists());

    // Exercise handle_remote_setup_in with --restore-codex-host, --reset-onboarding, text mode.
    handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            restore_codex_host: true,
            reset_onboarding: true,
            json: false,
            ..Default::default()
        },
    )
    .await
    .expect("setup restore codex + reset onboarding");

    let cfg2 = AutomationConfig::load(dir.path()).unwrap();
    assert!(!cfg2.onboarding.dismissed);
}

#[tokio::test]
async fn handle_local_computer_and_browser_cover_status_abort_and_errors() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();

    // Exercise handle_local_computer_in: status, abort trigger, abort reset, and error path.
    handle_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Status { verbose: false },
        },
    )
    .await
    .expect("local computer status");

    handle_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Abort {
                reset: false,
                reason: Some("test stop".into()),
            },
        },
    )
    .await
    .expect("local computer abort");

    handle_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Abort {
                reset: true,
                reason: None,
            },
        },
    )
    .await
    .expect("local computer abort reset");

    let click_err = handle_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Click(Box::new(ComputerClickArgs {
                element_index: None,
                x: None,
                y: None,
                button: "left".into(),
                click_count: 1,
                app: Some("Notes".into()),
                coordinate_space: None,
                snapshot_id: None,
                prefer_ax: None,
                no_ax_press: false,
                modifiers: Vec::new(),
                duration_ms: None,
            })),
        },
    )
    .await;
    assert!(click_err.is_err());

    // Exercise handle_local_browser_in: status, invalid CDP params error, and disconnected command error.
    handle_local_browser_in(
        dir.path(),
        &RemoteBrowserArgs {
            local: true,
            endpoint: None,
            action: RemoteBrowserAction::Status { verbose: false },
        },
    )
    .await
    .expect("local browser status");

    let bad_cdp = handle_local_browser_in(
        dir.path(),
        &RemoteBrowserArgs {
            local: true,
            endpoint: None,
            action: RemoteBrowserAction::Cdp(Box::new(BrowserCdpArgs {
                method: "Page.reload".into(),
                params: "{invalid".into(),
                tab_id: None,
            })),
        },
    )
    .await;
    assert!(bad_cdp.is_err());

    let disconnected_err = handle_local_browser_in(
        dir.path(),
        &RemoteBrowserArgs {
            local: true,
            endpoint: Some("http://127.0.0.1:1".into()),
            action: RemoteBrowserAction::CloseTab {
                tab_id: "missing".into(),
            },
        },
    )
    .await;
    assert!(disconnected_err.is_err());
}

#[test]
fn write_screenshot_if_present_handles_missing_valid_and_invalid_base64() {
    let dir = tempdir().unwrap();
    let noop_path = dir.path().join("noop.png");
    let mut noop_val = json!({"width": 10});
    write_screenshot_if_present(&mut noop_val, noop_path.to_str().unwrap())
        .expect("missing data_base64 is noop");
    assert!(!noop_path.exists());
    assert!(noop_val.get("saved_to").is_none());

    let ok_path = dir.path().join("ok.png");
    let mut ok_val = json!({
        "mime_type": "image/png",
        "width": 120,
        "height": 80,
        "data_base64": "AQID"
    });
    write_screenshot_if_present(&mut ok_val, ok_path.to_str().unwrap())
        .expect("valid base64 writes file");
    assert_eq!(std::fs::read(&ok_path).unwrap(), vec![1, 2, 3]);
    assert!(
        ok_val.get("data_base64").is_none(),
        "data_base64 must be omitted from stdout JSON when --output is set"
    );
    assert_eq!(ok_val["saved_to"], ok_path.to_str().unwrap());
    assert_eq!(ok_val["byte_length"], 3);
    assert_eq!(ok_val["width"], 120);
    assert_eq!(ok_val["height"], 80);
    assert_eq!(ok_val["mime_type"], "image/png");

    let bad_path = dir.path().join("bad.png");
    let mut bad_val = json!({"data_base64": "!!!not-base64!!!"});
    let err = write_screenshot_if_present(&mut bad_val, bad_path.to_str().unwrap());
    assert!(err.is_err());

    // Browser screenshot --output writes decoded PNG bytes and strips data_base64.
    let browser_shot_path = dir.path().join("page.png");
    let mut browser_shot_val = json!({
        "mime_type": "image/png",
        "width": 640,
        "height": 480,
        "data_base64": "AQIDBA=="
    });
    write_browser_action_output_if_present(
        &RemoteBrowserAction::Screenshot(Box::new(BrowserScreenshotArgs {
            tab_id: None,
            full_page: false,
            region: None,
            max_width: None,
            output: Some(browser_shot_path.to_str().unwrap().to_string()),
        })),
        &mut browser_shot_val,
    )
    .expect("valid browser screenshot writes file");
    assert_eq!(std::fs::read(&browser_shot_path).unwrap(), vec![1, 2, 3, 4]);
    assert!(browser_shot_val.get("data_base64").is_none());
    assert_eq!(
        browser_shot_val["saved_to"],
        browser_shot_path.to_str().unwrap()
    );
    assert_eq!(browser_shot_val["byte_length"], 4);

    // PrintPdf --output writes decoded PDF bytes, strips data_base64, and rejects invalid base64.
    let pdf_path = dir.path().join("out.pdf");
    let mut pdf_val = json!({"mime_type": "application/pdf", "data_base64": "JVBERi0xLjQK"});
    write_browser_action_output_if_present(
        &RemoteBrowserAction::PrintPdf(Box::new(BrowserPrintPdfArgs {
            landscape: true,
            no_background: false,
            paper_width: Some(8.5),
            paper_height: Some(11.0),
            output: Some(pdf_path.to_str().unwrap().to_string()),
            tab_id: None,
        })),
        &mut pdf_val,
    )
    .expect("valid pdf base64 writes file");
    assert_eq!(std::fs::read(&pdf_path).unwrap(), b"%PDF-1.4\n");
    assert!(pdf_val.get("data_base64").is_none());
    assert_eq!(pdf_val["saved_to"], pdf_path.to_str().unwrap());
    assert_eq!(pdf_val["byte_length"], 9);
    assert_eq!(pdf_val["mime_type"], "application/pdf");

    let mut bad_pdf_val = json!({"data_base64": "!!!invalid!!!"});
    let bad_pdf_err = write_browser_action_output_if_present(
        &RemoteBrowserAction::PrintPdf(Box::new(BrowserPrintPdfArgs {
            landscape: false,
            no_background: true,
            paper_width: None,
            paper_height: None,
            output: Some(dir.path().join("bad.pdf").to_str().unwrap().to_string()),
            tab_id: None,
        })),
        &mut bad_pdf_val,
    );
    assert!(bad_pdf_err.is_err());

    // Screenshot without --output preserves data_base64, and non-output actions are no-ops.
    let mut inline_shot = json!({"data_base64": "AQID"});
    write_browser_action_output_if_present(
        &RemoteBrowserAction::Screenshot(Box::new(BrowserScreenshotArgs {
            tab_id: None,
            full_page: false,
            region: None,
            max_width: None,
            output: None,
        })),
        &mut inline_shot,
    )
    .expect("screenshot without output is noop");
    assert_eq!(inline_shot["data_base64"], "AQID");
    let mut status_val = json!({});
    write_browser_action_output_if_present(
        &RemoteBrowserAction::Status { verbose: false },
        &mut status_val,
    )
    .expect("status action is noop");
}

#[tokio::test]
async fn batch_json_validation_rejects_malformed_and_non_array_steps() {
    let dir = tempdir().unwrap();

    assert!(parse_batch_steps(r#"[{"command":"status"}]"#, "computer").is_ok());
    assert!(parse_batch_steps("{not-json", "computer").is_err());
    assert!(parse_batch_steps(r#"{"command":"status"}"#, "browser").is_err());

    let comp_err = handle_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Batch(Box::new(AutomationBatchArgs {
                steps: "{bad-json".into(),
                stop_on_error: true,
                continue_on_error: false,
            })),
        },
    )
    .await;
    assert!(comp_err.is_err());

    let brow_err = handle_local_browser_in(
        dir.path(),
        &RemoteBrowserArgs {
            local: true,
            endpoint: None,
            action: RemoteBrowserAction::Batch(Box::new(AutomationBatchArgs {
                steps: r#"{"not":"an-array"}"#.into(),
                stop_on_error: true,
                continue_on_error: false,
            })),
        },
    )
    .await;
    assert!(brow_err.is_err());
}

#[tokio::test]
async fn format_doctor_report_covers_all_permission_states_and_branches() {
    let dir = tempdir().unwrap();
    let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
    let mut report = mgr.status_report().await;

    // Branch A: carrier warning present, all 4 PermissionState variants, disconnected, no browsers, prompt onboarding.
    report.permissions.carrier.warning = Some("CLI carrier warning".into());
    report.permissions.items = vec![
        PermissionItem {
            id: "p1".into(),
            title: "Accessibility".into(),
            state: PermissionState::Granted,
            required_for: "computer_use".into(),
            settings_url: None,
            guidance: "granted".into(),
        },
        PermissionItem {
            id: "p2".into(),
            title: "Screen Recording".into(),
            state: PermissionState::Denied,
            required_for: "computer_use".into(),
            settings_url: None,
            guidance: "enable it".into(),
        },
        PermissionItem {
            id: "p3".into(),
            title: "Automation".into(),
            state: PermissionState::Unknown,
            required_for: "computer_use".into(),
            settings_url: None,
            guidance: "check it".into(),
        },
        PermissionItem {
            id: "p4".into(),
            title: "Other".into(),
            state: PermissionState::NotRequired,
            required_for: "none".into(),
            settings_url: None,
            guidance: "n/a".into(),
        },
    ];
    report.browser.connected = false;
    report.browser.installed_browsers.clear();
    report.should_prompt_onboarding = true;

    let text_a = format_doctor_report(&report);
    assert!(text_a.contains("Notice: CLI carrier warning"));
    assert!(text_a.contains("[OK] Accessibility"));
    assert!(text_a.contains("[MISSING] Screen Recording"));
    assert!(text_a.contains("[CHECK] Automation"));
    assert!(text_a.contains("[N/A] Other"));
    assert!(text_a.contains("Guidance:"));
    assert!(text_a.contains("Installed Chromium Browsers: none detected"));
    assert!(text_a.contains("Tip: Run `bifrost remote setup --open --launch-browser`"));

    // Branch B: no carrier warning, connected, browsers detected, onboarding ready.
    report.permissions.carrier.warning = None;
    report.browser.connected = true;
    report.browser.installed_browsers = vec![
        InstalledBrowser {
            family: "chrome".into(),
            name: "Google Chrome".into(),
            executable_path: "/Applications/Google Chrome.app".into(),
        },
        InstalledBrowser {
            family: "edge".into(),
            name: "Microsoft Edge".into(),
            executable_path: "/Applications/Microsoft Edge.app".into(),
        },
    ];
    report.should_prompt_onboarding = false;

    report.permissions.computer_use_supported = true;
    report.permissions.computer_use_ready = false;
    let incomplete = format_doctor_report(&report);
    assert!(incomplete.contains("Helper permissions are not ready"));
    assert!(!incomplete.contains("Status: Ready"));
    report.permissions.computer_use_ready = true;
    let text_b = format_doctor_report(&report);
    assert!(!text_b.contains("Notice:"));
    assert!(!text_b.contains("Guidance:"));
    assert!(text_b.contains("Installed Chromium Browsers: Google Chrome, Microsoft Edge"));
    assert!(text_b.contains("Local Coding Agents (MCP):"));
    assert!(text_b.contains("Status: Ready for Computer Use & Browser Use."));
    let mut report_ok_helper = report.clone();
    report_ok_helper.cua_helper = Some(bifrost_automation::computer::CuaHelperStatus {
        installed: true,
        app_path: "Bifrost Computer Use.app".into(),
        bundle_id: "com.bifrost.computer-use".into(),
        signed: true,
        running: true,
        pid: Some(1234),
        bundle_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        protocol_version: Some(bifrost_automation::computer::CUA_HELPER_PROTOCOL_VERSION),
        required_protocol_version: bifrost_automation::computer::CUA_HELPER_PROTOCOL_VERSION,
        upgrade_required: false,
        accessibility_trusted: true,
        screen_recording_granted: true,
        automation_permission: bifrost_automation::permissions::PermissionState::Granted,
        overlay_available: true,
        screencapturekit_available: true,
        frontmost_app: None,
    });
    let formatted_ok = format_doctor_report(&report_ok_helper);
    let expected_proto = format!(
        "protocol=v{v} (required v{v})",
        v = bifrost_automation::computer::CUA_HELPER_PROTOCOL_VERSION
    );
    assert!(formatted_ok.contains(&expected_proto));
    assert!(!formatted_ok.contains("upgrade_required=true"));
}

#[tokio::test]
async fn print_startup_automation_hint_respects_env_and_dismissed_config() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();

    // 1. Disabled via env var -> early return.
    {
        let _disable = ScopedEnvVar::set(DISABLE_AUTOMATION_PROMPT_ENV, "1");
        print_startup_automation_hint(dir.path());
    }

    // 2. Env unset, onboarding dismissed -> early return.
    {
        let _enable = ScopedEnvVar::unset(DISABLE_AUTOMATION_PROMPT_ENV);
        let mut cfg = AutomationConfig::default();
        cfg.onboarding.dismissed = true;
        cfg.save(dir.path()).unwrap();
        print_startup_automation_hint(dir.path());

        // 3. Env unset, onboarding NOT dismissed -> probes permissions and prints hint if incomplete.
        cfg.onboarding.dismissed = false;
        cfg.save(dir.path()).unwrap();
        print_startup_automation_hint(dir.path());
    }

    // 4. Pure hint formatter covers all branches deterministically regardless of host TCC state.
    let mut cfg = AutomationConfig::default();
    let mut perms = bifrost_automation::permissions::probe_permissions();
    perms.computer_use_supported = true;
    perms.computer_use_ready = false;
    let hint = format_startup_automation_hint(&cfg, &perms).expect("expected hint");
    assert!(hint.contains("OS permissions incomplete"));
    assert!(hint.contains("bifrost remote setup --open"));

    perms.computer_use_ready = true;
    assert!(format_startup_automation_hint(&cfg, &perms).is_none());

    cfg.onboarding.dismissed = true;
    perms.computer_use_ready = false;
    assert!(format_startup_automation_hint(&cfg, &perms).is_none());
}

#[tokio::test]
async fn handle_remote_setup_launch_browser_and_error_paths() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let native_hosts = dir.path().join("native-hosts");
    std::fs::create_dir_all(&native_hosts).unwrap();
    let _native_override = ScopedEnvVar::set(
        "BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE",
        native_hosts.as_os_str(),
    );

    // launch_browser=true with a non-existent preferred_browser fails fast without spawning a real browser.
    let mut cfg = AutomationConfig::default();
    cfg.browser_use.preferred_browser = "/nonexistent/bifrost-test-browser-bin".into();
    cfg.browser_use.cdp_endpoint = Some("http://127.0.0.1:1".into());
    cfg.save(dir.path()).unwrap();

    handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            launch_browser: true,
            json: true,
            ..Default::default()
        },
    )
    .await
    .expect("setup with launch_browser swallows launch failure gracefully");

    // Regular file as data_dir exercises error propagation in dismiss, install_extension, and codex_compat.
    let blocking_file = dir.path().join("file_not_dir");
    std::fs::write(&blocking_file, b"x").unwrap();

    let dismiss_err = handle_remote_setup_in(
        &blocking_file,
        &RemoteSetupArgs {
            dismiss: true,
            ..Default::default()
        },
    )
    .await;
    assert!(dismiss_err.is_err());

    let install_err = handle_remote_setup_in(
        &blocking_file,
        &RemoteSetupArgs {
            install_extension: true,
            ..Default::default()
        },
    )
    .await;
    assert!(install_err.is_err());
}

#[test]
fn cua_helper_invocation_parser_matches_bundle_and_hidden_subcommand() {
    let default_dir = Path::new("/tmp/default-bifrost-dir");

    // Normal CLI invocation does not trigger helper fast-path.
    assert_eq!(
        parse_cua_helper_invocation_with_default(["bifrost", "remote", "doctor"], default_dir),
        None
    );

    // Invoked via macOS bundle binary name (`BifrostComputerUse`) with default or custom --data-dir.
    assert_eq!(
        parse_cua_helper_invocation_with_default(
            ["/Applications/Bifrost Computer Use.app/Contents/MacOS/BifrostComputerUse"],
            default_dir
        ),
        Some(default_dir.to_path_buf())
    );
    assert_eq!(
        parse_cua_helper_invocation_with_default(
            [
                "/Applications/Bifrost Computer Use.app/Contents/MacOS/BifrostComputerUse",
                "--data-dir",
                "/tmp/custom-dir"
            ],
            default_dir
        ),
        Some(PathBuf::from("/tmp/custom-dir"))
    );

    // Invoked via hidden subcommand `bifrost __cua-helper --data-dir=...`.
    assert_eq!(
        parse_cua_helper_invocation_with_default(["bifrost", "__cua-helper"], default_dir),
        Some(default_dir.to_path_buf())
    );
    assert_eq!(
        parse_cua_helper_invocation_with_default(
            ["bifrost", "__cua-helper", "--data-dir=/tmp/eq-dir"],
            default_dir
        ),
        Some(PathBuf::from("/tmp/eq-dir"))
    );
}

#[tokio::test]
async fn repl_args_builder_and_local_execution_cover_all_modes() {
    use clap::Parser;
    use std::io::Cursor;

    #[derive(Parser)]
    struct TestReplCli {
        #[command(flatten)]
        args: RemoteReplArgs,
    }

    let dir = tempdir().unwrap();

    // 1. --docs mode routes to repl_docs.
    let parsed_docs = TestReplCli::try_parse_from(["repl", "--docs", "computer"]).unwrap();
    let (op, payload) =
        build_repl_remote_args_with_reader(&parsed_docs.args, Option::<Cursor<&[u8]>>::None)
            .unwrap();
    assert_eq!(op, "repl_docs");
    assert_eq!(payload["topic"], "computer");

    // 2. --code mode forwards session, timeout, endpoint, reset, close.
    let parsed_code = TestReplCli::try_parse_from([
        "repl",
        "--local",
        "--session",
        "s1",
        "--reset",
        "--timeout-ms",
        "12000",
        "--endpoint",
        "http://127.0.0.1:9222",
        "--code",
        "1 + 2",
    ])
    .unwrap();
    let (op, payload) =
        build_repl_remote_args_with_reader(&parsed_code.args, Option::<Cursor<&[u8]>>::None)
            .unwrap();
    assert_eq!(op, "repl");
    assert_eq!(payload["session_id"], "s1");
    assert_eq!(payload["reset"], true);
    assert_eq!(payload["close"], false);
    assert_eq!(payload["timeout_ms"], 12000);
    assert_eq!(payload["endpoint"], "http://127.0.0.1:9222");
    assert_eq!(payload["code"], "1 + 2");

    // 3. --file mode reads JavaScript file contents.
    let script_path = dir.path().join("demo.js");
    std::fs::write(&script_path, "const x = 40; x + 2;").unwrap();
    let parsed_file =
        TestReplCli::try_parse_from(["repl", "--file", script_path.to_str().unwrap()]).unwrap();
    let (op, payload) =
        build_repl_remote_args_with_reader(&parsed_file.args, Option::<Cursor<&[u8]>>::None)
            .unwrap();
    assert_eq!(op, "repl");
    assert_eq!(payload["code"], "const x = 40; x + 2;");

    // Missing file fails cleanly.
    let missing =
        TestReplCli::try_parse_from(["repl", "--file", "/nonexistent/bifrost-repl-missing.js"])
            .unwrap();
    assert!(
        build_repl_remote_args_with_reader(&missing.args, Option::<Cursor<&[u8]>>::None).is_err()
    );

    // 4. Stdin fallback reads code when neither --code nor --file is supplied.
    let parsed_stdin = TestReplCli::try_parse_from(["repl", "--session", "stdin-s"]).unwrap();
    let (op, payload) = build_repl_remote_args_with_reader(
        &parsed_stdin.args,
        Some(Cursor::new(b"6 * 7".as_slice())),
    )
    .unwrap();
    assert_eq!(op, "repl");
    assert_eq!(payload["code"], "6 * 7");

    // Empty stdin without --reset/--close fails cleanly.
    assert!(build_repl_remote_args_with_reader(
        &parsed_stdin.args,
        Some(Cursor::new(b"   \n".as_slice())),
    )
    .is_err());

    // 5. Standalone --reset and --close do not require code or stdin.
    let parsed_close = TestReplCli::try_parse_from(["repl", "--session", "s2", "--close"]).unwrap();
    let (op, payload) =
        build_repl_remote_args_with_reader(&parsed_close.args, Option::<Cursor<&[u8]>>::None)
            .unwrap();
    assert_eq!(op, "repl");
    assert_eq!(payload["close"], true);
    assert!(payload.get("code").is_none());

    // 6. Local execution via handle_local_repl_in for --docs, --code, and --close.
    handle_local_repl_in(dir.path(), &parsed_docs.args)
        .await
        .expect("local repl docs");
    handle_local_repl_in(dir.path(), &parsed_code.args)
        .await
        .expect("local repl code");
    handle_local_repl_in(dir.path(), &parsed_close.args)
        .await
        .expect("local repl close");
}

#[test]
fn helper_setup_requests_only_missing_actionable_permissions_and_reports_errors() {
    use PermissionState::{Denied, Granted, Unknown};
    let item = |id: &str, state, settings_url| PermissionItem {
        id: id.into(),
        state,
        settings_url,
        title: id.into(),
        required_for: String::new(),
        guidance: String::new(),
    };
    let items = [
        item("accessibility", Granted, Some("ax".into())),
        item("screen_recording", Denied, Some("sr".into())),
        item("automation", Unknown, Some("ae".into())),
        item("offline", Unknown, None),
    ];
    let mut requests = Vec::new();
    request_missing_helper_permissions(&items, |id| {
        requests.push(id.to_string());
        Ok(())
    })
    .unwrap();
    assert_eq!(requests, ["screen_recording", "automation"]);
    let err = request_missing_helper_permissions(&items, |id| Err(BifrostError::Config(id.into())))
        .unwrap_err();
    assert!(err.to_string().contains("screen_recording"));
}

#[tokio::test]
async fn handle_remote_setup_install_and_launch_helper_flags_work_in_dry_run() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let _dry_open = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");

    let res = handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            install_helper: true,
            launch_helper: true,
            json: true,
            ..Default::default()
        },
    )
    .await;

    #[cfg(target_os = "macos")]
    res.expect("setup --install-helper --launch-helper succeeds in dry-run on macOS");
    #[cfg(not(target_os = "macos"))]
    let _ = res;
}

#[tokio::test]
async fn handle_install_mcp_and_setup_install_agents_are_isolated() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let fake_home = tempdir().unwrap();
    std::fs::create_dir_all(fake_home.path().join(".codex")).unwrap();
    std::fs::write(
        fake_home.path().join(".codex/config.toml"),
        "# keep me\nmodel = \"o3\"\n",
    )
    .unwrap();
    std::fs::write(fake_home.path().join(".claude.json"), "{}").unwrap();

    let _home_guard = ScopedEnvVar::set(
        bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV,
        fake_home.path().as_os_str(),
    );

    // Dry-run JSON & text do not mutate files.
    let dry = apply_install_mcp(&InstallMcpArgs {
        dry_run: true,
        ..Default::default()
    })
    .expect("dry run install-mcp");
    assert_eq!(dry.results.len(), 2);
    assert!(dry.results.iter().all(|r| r.action == "would_install"));
    handle_install_mcp(&InstallMcpArgs {
        dry_run: true,
        json: true,
        ..Default::default()
    })
    .expect("handle_install_mcp dry json");

    // `remote setup --install-agents` registers detected local agents.
    handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            install_agents: true,
            agent_mode: "repl".to_string(),
            json: true,
            ..Default::default()
        },
    )
    .await
    .expect("setup --install-agents");

    let codex_content =
        std::fs::read_to_string(fake_home.path().join(".codex/config.toml")).unwrap();
    assert!(codex_content.contains("# keep me"));
    assert!(codex_content.contains("[mcp_servers.bifrost]"));

    // Doctor report formats detected registered, unregistered, and error agents cleanly.
    let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
    let mut report = mgr.status_report().await;
    report
        .local_agents
        .push(bifrost_automation::agent_mcp::AgentMcpStatus {
            id: bifrost_automation::agent_mcp::AgentKind::Cursor,
            name: "Cursor".into(),
            config_path: "~/.cursor/mcp.json".into(),
            config_format: "json".into(),
            detected: true,
            config_exists: false,
            registered: false,
            command: None,
            args: Vec::new(),
            mode: None,
            error: None,
        });
    report
        .local_agents
        .push(bifrost_automation::agent_mcp::AgentMcpStatus {
            id: bifrost_automation::agent_mcp::AgentKind::OpenCode,
            name: "OpenCode".into(),
            config_path: "~/.config/opencode/opencode.json".into(),
            config_format: "json".into(),
            detected: true,
            config_exists: true,
            registered: false,
            command: None,
            args: Vec::new(),
            mode: None,
            error: Some("invalid JSON".into()),
        });
    let doctor_text = format_doctor_report(&report);
    assert!(doctor_text.contains("[MCP OK] Codex"));
    assert!(doctor_text.contains("[UNREGISTERED] Cursor"));
    assert!(doctor_text.contains("[ERR] OpenCode"));
    assert!(doctor_text.contains("bifrost install-mcp"));

    // `remote setup --uninstall-agents` removes entries cleanly.
    handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            uninstall_agents: true,
            ..Default::default()
        },
    )
    .await
    .expect("setup --uninstall-agents");
    let codex_after = std::fs::read_to_string(fake_home.path().join(".codex/config.toml")).unwrap();
    assert!(!codex_after.contains("mcp_servers.bifrost"));

    // `handle_install_mcp` text mode and invalid agent error branch.
    handle_install_mcp(&InstallMcpArgs {
        agent: vec!["codex".to_string()],
        mode: "full".to_string(),
        ..Default::default()
    })
    .expect("install codex full");
    assert!(handle_install_mcp(&InstallMcpArgs {
        agent: vec!["invalid-agent".to_string()],
        ..Default::default()
    })
    .is_err());

    // LocalReplArgs conversion honors default local vs remote target.
    let local_repl = LocalReplArgs {
        target: None,
        remote: false,
        local: false,
        code: Some("1+1".into()),
        file: None,
        session: "s1".into(),
        reset: false,
        close: false,
        timeout_ms: 5000,
        docs: None,
        include_docs: false,
        endpoint: None,
    };
    assert!(RemoteReplArgs::from(&local_repl).local);
    let remote_repl = LocalReplArgs {
        target: Some("mac-mini".into()),
        ..local_repl
    };
    assert!(!RemoteReplArgs::from(&remote_repl).local);

    // Doctor report when no local coding agents are detected.
    report.local_agents.clear();
    let empty_agents_doc = format_doctor_report(&report);
    assert!(empty_agents_doc.contains("None detected"));
}
