use super::*;
use bifrost_automation::browser::discovery::InstalledBrowser;
use bifrost_automation::config::AutomationConfig;
use bifrost_automation::permissions::PermissionItem;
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

    fn unset(key: &'static str) -> Self {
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

#[tokio::test]
async fn local_cli_handlers_persist_repl_and_browser_state_through_local_host() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();

    // Verify invocation parser and spawn heuristics.
    let parsed_host = parse_local_automation_host_invocation_with_default(
        [
            "bifrost",
            bifrost_automation::local_host::LOCAL_AUTOMATION_HOST_SUBCOMMAND,
            "--data-dir",
            "/tmp/custom-dir",
            "--idle-ttl-secs",
            "45",
        ],
        dir.path(),
    );
    assert_eq!(
        parsed_host,
        Some((PathBuf::from("/tmp/custom-dir"), Some(45)))
    );
    let parsed_eq = parse_local_automation_host_invocation_with_default(
        [
            "bifrost",
            bifrost_automation::local_host::LOCAL_AUTOMATION_HOST_SUBCOMMAND,
            "--data-dir=/tmp/eq-dir",
            "--idle-ttl-secs=90",
        ],
        dir.path(),
    );
    assert_eq!(parsed_eq, Some((PathBuf::from("/tmp/eq-dir"), Some(90))));
    assert!(parse_local_automation_host_invocation_with_default(
        ["bifrost", "repl", "--docs", "all"],
        dir.path()
    )
    .is_none());

    assert!(!repl_should_spawn_host("repl_docs", &json!({})));
    assert!(!repl_should_spawn_host("repl", &json!({ "close": true })));
    assert!(repl_should_spawn_host("repl", &json!({ "code": "1+1" })));
    assert!(!computer_should_spawn_host("status", &json!({})));
    assert!(!computer_should_spawn_host(
        "abort",
        &json!({ "reset": true })
    ));
    assert!(computer_should_spawn_host("state", &json!({})));
    assert!(computer_should_spawn_host(
        "abort",
        &json!({ "reset": false })
    ));
    assert!(!browser_should_spawn_host("status", &json!({})));
    assert!(!browser_should_spawn_host(
        "history",
        &json!({ "scope": "browser" })
    ));
    assert!(browser_should_spawn_host(
        "claim_tab",
        &json!({ "tab_id": "t1" })
    ));
    assert!(browser_should_spawn_host("state", &json!({})));
    assert!(browser_should_spawn_host(
        "history",
        &json!({ "scope": "tab" })
    ));

    // Verify detached host command builder sets subcommand + --data-dir.
    let host_cmd = build_local_automation_host_command(Path::new("/usr/bin/bifrost"), dir.path());
    let argv: Vec<String> = host_cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        argv,
        vec![
            bifrost_automation::local_host::LOCAL_AUTOMATION_HOST_SUBCOMMAND.to_string(),
            "--data-dir".to_string(),
            dir.path().display().to_string(),
        ]
    );
    assert!(!should_auto_spawn_local_host());

    // Start an in-process local automation host server on `dir` so execute_local_*_in exercises
    // the exact loopback TCP RPC path used across separate CLI invocations.
    let mgr = std::sync::Arc::new(AutomationManager::new(dir.path().to_path_buf(), None));
    let host = bifrost_automation::local_host::start_local_automation_host(
        mgr,
        std::time::Duration::from_secs(30),
    )
    .await
    .expect("start local host");

    // 1. REPL --docs executes instantaneously without disturbing sessions.
    let docs_res = execute_local_repl_in(
        dir.path(),
        &RemoteReplArgs {
            local: true,
            code: None,
            file: None,
            session: "cli-s1".into(),
            reset: false,
            close: false,
            timeout_ms: 5_000,
            docs: Some("browser".into()),
            include_docs: false,
            endpoint: None,
        },
    )
    .await
    .expect("repl --docs");
    assert_eq!(docs_res["topic"], "browser");

    // 2. Two separate execute_local_repl_in calls preserve globalThis and increment eval_count!
    let turn1 = execute_local_repl_in(
        dir.path(),
        &RemoteReplArgs {
            local: true,
            code: Some("globalThis.cliVal = 'hello'; cliVal".into()),
            file: None,
            session: "cli-s1".into(),
            reset: false,
            close: false,
            timeout_ms: 5_000,
            docs: None,
            include_docs: false,
            endpoint: None,
        },
    )
    .await
    .expect("repl turn 1");
    assert_eq!(turn1["value"], "hello");
    assert_eq!(turn1["eval_count"], 1);
    assert!(turn1.get("api_docs").is_none());

    let turn2 = execute_local_repl_in(
        dir.path(),
        &RemoteReplArgs {
            local: true,
            code: Some("globalThis.cliVal + '-world'".into()),
            file: None,
            session: "cli-s1".into(),
            reset: false,
            close: false,
            timeout_ms: 5_000,
            docs: None,
            include_docs: false,
            endpoint: None,
        },
    )
    .await
    .expect("repl turn 2");
    assert_eq!(turn2["value"], "hello-world");
    assert_eq!(turn2["eval_count"], 2);

    // 3. Two separate execute_local_browser_in calls persist claim-tab -> release-tab against a live CDP tab!
    let cdp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cdp_port = cdp_listener.local_addr().unwrap().port();
    let cdp_task = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for _ in 0..4 {
            let Ok((mut sock, _)) = cdp_listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = r#"[{"id":"tab-99","type":"page","title":"Demo","url":"https://example.com","webSocketDebuggerUrl":"ws://127.0.0.1:1/devtools/page/tab-99"}]"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let mock_ep = Some(format!("http://127.0.0.1:{cdp_port}"));

    let claim = execute_local_browser_in(
        dir.path(),
        &RemoteBrowserArgs {
            local: true,
            endpoint: mock_ep.clone(),
            action: RemoteBrowserAction::ClaimTab {
                tab_id: "tab-99".into(),
            },
        },
    )
    .await
    .expect("claim-tab");
    assert_eq!(claim["claimed"], true);

    // Nonexistent tab is rejected by claim-tab (OBS-P1-08).
    assert!(execute_local_browser_in(
        dir.path(),
        &RemoteBrowserArgs {
            local: true,
            endpoint: mock_ep,
            action: RemoteBrowserAction::ClaimTab {
                tab_id: "ghost-tab".into(),
            },
        },
    )
    .await
    .is_err());

    let release = execute_local_browser_in(
        dir.path(),
        &RemoteBrowserArgs {
            local: true,
            endpoint: None,
            action: RemoteBrowserAction::ReleaseTab {
                tab_id: "tab-99".into(),
            },
        },
    )
    .await
    .expect("release-tab");
    assert_eq!(release["was_claimed"], true);
    cdp_task.abort();

    // 4. Computer status & abort persist across separate execute_local_computer_in calls!
    let abort_on = execute_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Abort {
                reset: false,
                reason: Some("cli-persist-check".into()),
            },
        },
    )
    .await
    .expect("abort trigger");
    assert_eq!(abort_on["aborted"], true);

    let comp_status_compact = execute_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Status { verbose: false },
        },
    )
    .await
    .expect("compact computer status via host");
    assert_eq!(comp_status_compact["abort"]["aborted"], true);
    assert!(comp_status_compact.get("local_agents").is_none());

    let comp_status = execute_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Status { verbose: true },
        },
    )
    .await
    .expect("verbose computer status via host");
    assert_eq!(comp_status["abort"]["aborted"], true);
    assert!(comp_status["local_agents"].is_object());

    let abort_off = execute_local_computer_in(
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
    .expect("abort reset");
    assert_eq!(abort_off["aborted"], false);

    // 5. Closing the last REPL session cleanly shuts down the host because no state remains!
    let close_res = execute_local_repl_in(
        dir.path(),
        &RemoteReplArgs {
            local: true,
            code: None,
            file: None,
            session: "cli-s1".into(),
            reset: false,
            close: true,
            timeout_ms: 5_000,
            docs: None,
            include_docs: false,
            endpoint: None,
        },
    )
    .await
    .expect("repl --close");
    assert_eq!(close_res["closed"], true);

    tokio::time::timeout(std::time::Duration::from_secs(2), host.shutdown())
        .await
        .expect("host shutdown completes cleanly");

    // In-process override bypasses local host lookup cleanly.
    let _in_proc = ScopedEnvVar::set(
        bifrost_automation::local_host::LOCAL_AUTOMATION_IN_PROCESS_ENV,
        "1",
    );
    assert!(resolve_local_host_client(dir.path(), true)
        .await
        .unwrap()
        .is_none());

    // run_local_automation_host_from_args returns None for normal CLI commands and Some(0) for
    // a short-TTL hidden host invocation on a background thread.
    assert_eq!(
        run_local_automation_host_from_args(["bifrost", "status"], dir.path()),
        None
    );
    let prev_data_dir = bifrost_storage::data_dir();
    let host_dir = tempdir().unwrap();
    let host_dir_path = host_dir.path().to_path_buf();
    let exit_code = tokio::task::spawn_blocking(move || {
        run_local_automation_host_from_args(
            [
                "bifrost",
                bifrost_automation::local_host::LOCAL_AUTOMATION_HOST_SUBCOMMAND,
                "--data-dir",
                host_dir_path.to_str().unwrap(),
                "--idle-ttl-secs",
                "1",
            ],
            &host_dir_path,
        )
    })
    .await
    .unwrap();
    bifrost_storage::set_data_dir(prev_data_dir);
    assert_eq!(exit_code, Some(0));
}

#[tokio::test]
async fn top_level_local_first_handlers_run_locally_and_error_on_missing_remote_target() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let fake_home = tempdir().unwrap();
    let _data_guard = ScopedEnvVar::set("BIFROST_DATA_DIR", dir.path().as_os_str());
    let _home_guard = ScopedEnvVar::set(
        bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV,
        fake_home.path().as_os_str(),
    );

    let relay = "://invalid-relay".to_string();

    std::thread::spawn(move || {
        handle_top_level_computer(
            LocalComputerArgs {
                target: None,
                remote: false,
                local: false,
                action: RemoteComputerAction::Status { verbose: false },
            },
            relay.clone(),
        )
        .expect("top-level local computer status");

        handle_top_level_browser(
            LocalBrowserArgs {
                endpoint: None,
                target: None,
                remote: false,
                local: false,
                action: RemoteBrowserAction::Status { verbose: false },
            },
            relay.clone(),
        )
        .expect("top-level local browser status");

        handle_top_level_repl(
            LocalReplArgs {
                target: None,
                remote: false,
                local: false,
                code: None,
                file: None,
                session: "top-repl".into(),
                reset: false,
                close: false,
                timeout_ms: 5000,
                docs: Some("browser".into()),
                include_docs: false,
                endpoint: None,
            },
            relay.clone(),
        )
        .expect("top-level local repl docs");

        assert!(handle_top_level_computer(
            LocalComputerArgs {
                target: Some("nonexistent-device".into()),
                remote: false,
                local: false,
                action: RemoteComputerAction::Status { verbose: false },
            },
            relay.clone(),
        )
        .is_err());

        assert!(handle_top_level_browser(
            LocalBrowserArgs {
                endpoint: None,
                target: Some("nonexistent-device".into()),
                remote: false,
                local: false,
                action: RemoteBrowserAction::Status { verbose: false },
            },
            relay.clone(),
        )
        .is_err());

        assert!(handle_top_level_repl(
            LocalReplArgs {
                target: Some("nonexistent-device".into()),
                remote: false,
                local: false,
                code: Some("1+1".into()),
                file: None,
                session: "s".into(),
                reset: false,
                close: false,
                timeout_ms: 5000,
                docs: None,
                include_docs: false,
                endpoint: None,
            },
            relay,
        )
        .is_err());
    })
    .join()
    .expect("top-level handler thread panicked");
}

#[tokio::test]
async fn batch_failure_error_and_repl_include_docs_and_format_args_work() {
    let ok_none = batch_failure_error(
        "browser",
        &json!({ "ok": true, "completed": 1, "total": 1 }),
    );
    assert!(ok_none.is_none());

    let fail_err = batch_failure_error(
        "computer",
        &json!({
            "ok": false,
            "completed": 1,
            "total": 3,
            "failed_index": 1,
            "skipped_indices": [2]
        }),
    )
    .expect("failed batch produces non-zero error");
    let raw = match fail_err {
        bifrost_core::BifrostError::Config(s) => s,
        other => panic!("unexpected error variant: {other:?}"),
    };
    let parsed = bifrost_automation::error::StructuredAutomationError::from_json_str(&raw)
        .expect("structured batch error json");
    assert_eq!(parsed.error_code, "BATCH_PARTIAL_FAILURE");
    assert_eq!(parsed.details.as_ref().unwrap()["failed_index"], 1);
    assert_eq!(
        parsed.details.as_ref().unwrap()["skipped_indices"],
        json!([2])
    );

    let (op, payload) = build_repl_remote_args(&RemoteReplArgs {
        code: Some("1+1".into()),
        file: None,
        session: "s1".into(),
        reset: false,
        close: false,
        timeout_ms: 5000,
        docs: None,
        include_docs: true,
        endpoint: None,
        local: true,
    })
    .unwrap();
    assert_eq!(op, "repl");
    assert_eq!(payload["include_docs"], true);

    let (b_op, b_args) = build_browser_remote_args(
        &RemoteBrowserAction::ExtractContent(Box::new(BrowserExtractContentArgs {
            tab_id: None,
            selector: None,
            max_chars: Some(4000),
            full_page: false,
            format: Some("both".into()),
        })),
        None,
    )
    .unwrap();
    assert_eq!(b_op, "extract_content");
    assert_eq!(b_args["format"], "both");

    let (c_op, c_args) =
        build_computer_remote_args(&RemoteComputerAction::Status { verbose: true });
    assert_eq!(c_op, "status");
    assert_eq!(c_args["verbose"], true);
}

#[test]
fn write_to_ignoring_broken_pipe_swallows_broken_pipe_and_propagates_other_io_errors() {
    struct BrokenPipeWriter;
    impl std::io::Write for BrokenPipeWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
    }

    struct FlushBrokenPipeWriter(Vec<u8>);
    impl std::io::Write for FlushBrokenPipeWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
        }
    }

    struct PermissionDeniedWriter;
    impl std::io::Write for PermissionDeniedWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut bp = BrokenPipeWriter;
    write_to_ignoring_broken_pipe(&mut bp, "hello", true).expect("broken pipe line ok");
    write_to_ignoring_broken_pipe(&mut bp, "hello", false).expect("broken pipe raw ok");

    let mut flush_bp = FlushBrokenPipeWriter(Vec::new());
    write_to_ignoring_broken_pipe(&mut flush_bp, "hello", true).expect("flush broken pipe ok");

    let mut denied = PermissionDeniedWriter;
    let err = write_to_ignoring_broken_pipe(&mut denied, "hello", true).unwrap_err();
    assert!(
        matches!(err, BifrostError::Io(io_err) if io_err.kind() == std::io::ErrorKind::PermissionDenied)
    );

    let mut ok_buf = Vec::new();
    write_to_ignoring_broken_pipe(&mut ok_buf, "hello", true).expect("normal line ok");
    assert_eq!(ok_buf, b"hello\n");

    let mut raw_buf = Vec::new();
    write_to_ignoring_broken_pipe(&mut raw_buf, "hello", false).expect("normal raw ok");
    assert_eq!(raw_buf, b"hello");
}

#[tokio::test]
async fn format_doctor_report_displays_extension_host_version_and_drift_warning() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mgr = bifrost_automation::AutomationManager::new(dir.path().to_path_buf(), None);
    let mut report = mgr.status_report().await;
    report.browser.connected = true;
    report.browser.connection_mode = "codex_extension".to_string();
    report.browser.extension.bridge_connected = true;
    report.browser.extension.host_version = Some("0.0.215".to_string());
    report.browser.extension.host_version_mismatch = true;
    report.browser.extension.host_version_warning =
        Some("Running browser-host v0.0.215 differs from current Bifrost".to_string());
    let rendered = format_doctor_report(&report);
    assert!(rendered.contains("Extension Host Version: 0.0.215"));
    assert!(rendered.contains("Warning: Running browser-host v0.0.215 differs"));
}

#[tokio::test]
async fn format_doctor_report_renders_disconnected_auto_recovery_and_recommended_actions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = bifrost_automation::config::AutomationConfig::default();
    cfg.browser_use.managed_cdp_port = 1;
    cfg.browser_use.auto_enable_codex_compat = false;
    cfg.save(dir.path()).unwrap();

    let mgr = bifrost_automation::AutomationManager::new(dir.path().to_path_buf(), None);
    let mut report = mgr.status_report().await;
    report.browser.connected = false;
    let (guidance, actions, steps) =
        bifrost_automation::browser::recovery::build_disconnected_guidance(
            &report.browser.extension,
            false,
            None,
            9222,
        );
    report.browser.setup_guidance = guidance;
    report.browser.recommended_actions = actions;
    report.browser.next_steps = steps;
    report.browser.auto_recovery = Some(
        bifrost_automation::browser::recovery::BrowserAutoRecoveryReport {
            attempted: true,
            strategy: "codex_compat".to_string(),
            outcome: "enabled_waiting_extension".to_string(),
            message: "Auto-enabled codex_compat; reload extension to connect.".to_string(),
            error: None,
        },
    );

    let rendered = format_doctor_report(&report);
    assert!(rendered.contains("Guidance:"));
    assert!(rendered.contains("Auto-Recovery (enabled_waiting_extension):"));
    assert!(rendered.contains("Recommended Actions:"));
    assert!(rendered.contains("bifrost remote setup --install-extension"));
    assert!(rendered.contains("codex_compat"));
    assert!(rendered.contains("bifrost browser launch"));
    assert!(rendered.contains("--remote-debugging-port=9222"));
}
