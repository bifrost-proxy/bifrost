use super::extra_tests::ScopedEnvVar;
use super::*;
use tempfile::tempdir;

use crate::TEST_ENV_LOCK as CLI_ENV_LOCK;

#[tokio::test]
async fn local_cli_handlers_persist_repl_and_browser_state_through_local_host() {
    let _lock = CLI_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();

    // Verify invocation parser and spawn heuristics.
    let custom_dir = dir.path().join("custom-dir");
    let custom_dir_str = custom_dir.to_string_lossy().into_owned();
    let parsed_host = parse_local_automation_host_invocation_with_default(
        [
            "bifrost",
            bifrost_automation::local_host::LOCAL_AUTOMATION_HOST_SUBCOMMAND,
            "--data-dir",
            custom_dir_str.as_str(),
            "--idle-ttl-secs",
            "45",
        ],
        dir.path(),
    );
    assert_eq!(parsed_host, Some((custom_dir, Some(45))));
    let eq_dir = dir.path().join("eq-dir");
    let eq_dir_arg = format!("--data-dir={}", eq_dir.display());
    let parsed_eq = parse_local_automation_host_invocation_with_default(
        [
            "bifrost",
            bifrost_automation::local_host::LOCAL_AUTOMATION_HOST_SUBCOMMAND,
            eq_dir_arg.as_str(),
            "--idle-ttl-secs=90",
        ],
        dir.path(),
    );
    assert_eq!(parsed_eq, Some((eq_dir, Some(90))));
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
