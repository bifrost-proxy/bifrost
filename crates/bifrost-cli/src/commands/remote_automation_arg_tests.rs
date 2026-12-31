use super::*;
use clap::Parser;
use tempfile::tempdir;

#[derive(Parser)]
struct TestComputerCli {
    #[command(flatten)]
    args: RemoteComputerArgs,
}

#[derive(Parser)]
struct TestBrowserCli {
    #[command(flatten)]
    args: RemoteBrowserArgs,
}

fn parse_computer(cmdline: &str) -> (String, Value) {
    let mut full = vec!["computer"];
    full.extend(cmdline.split_whitespace());
    let parsed = TestComputerCli::try_parse_from(full).expect("parse computer cli");
    build_computer_remote_args(&parsed.args.action)
}

fn parse_browser(cmdline: &str) -> (String, Value) {
    let mut full = vec!["browser", "--endpoint", "http://127.0.0.1:9222"];
    full.extend(cmdline.split_whitespace());
    let parsed = TestBrowserCli::try_parse_from(full).expect("parse browser cli");
    build_browser_remote_args(&parsed.args.action, parsed.args.endpoint.as_deref())
        .expect("build browser args")
}

#[test]
fn builds_computer_and_browser_remote_args() {
    let computer_cases = [
        ("status", "status"),
        ("apps --include-installed", "apps"),
        ("windows --app Safari", "windows"),
        ("state --app Notes --pid 12 --disable-diff --window-id 7 --query Save --max-depth 6 --max-nodes 300 --include-document-text", "state"),
        ("screenshot --window-id 7 --app Notes --display-index 1 --all-displays", "screenshot"),
        ("activate Notes", "activate"),
        ("launch-app com.apple.Notes", "launch_app"),
        ("mouse-move --element-index 2 --x 100 --y 200 --dx 5 --dy -5 --relative --coordinate-space image", "mouse_move"),
        ("window-manage --window-id 9 --app Safari --focus --x 10 --y 20 --width 800 --height 600 --action minimize", "window_manage"),
        ("click --element-index 3 --app Notes --coordinate-space image --no-ax-press --modifiers Super --modifiers Shift --duration-ms 120", "click"),
        ("set-value --element-index 4 --value abc --app Notes", "set_value"),
        ("perform-action --element-index 4 --action AXPress", "perform_action"),
        ("perform-secondary-action --element-index 4 --action AXShowMenu", "perform_secondary_action"),
        ("select-text --element-index 4 --text hello --prefix pre --suffix suf --start 0 --length 5 --selection-type cursor_after", "select_text"),
        ("type-text hi", "type_text"),
        ("press-key Return --duration-ms 150 --action press", "press_key"),
        ("key-down Shift", "key_down"),
        ("key-up Shift", "key_up"),
        ("scroll --direction down --amount 4 --x 10 --y 20 --unit page --pages 1.5", "scroll"),
        ("drag --from-x 1 --from-y 2 --to-x 3 --to-y 4 --steps 10 --duration-ms 200 --coordinate-space logical", "drag"),
        ("drag-start --x 10 --y 20 --coordinate-space image --modifiers Shift", "drag_start"),
        ("drag-move --x 30 --y 40 --steps 6 --duration-ms 150 --coordinate-space image --modifiers Shift", "drag_move"),
        ("drag-end --x 50 --y 60 --coordinate-space image --modifiers Shift", "drag_end"),
        ("clipboard-get", "clipboard_get"),
        ("clipboard-set hello --html <b>hello</b> --markdown **hello**", "clipboard_set"),
        ("paste p --html <b>p</b> --markdown **p**", "paste"),
        (r#"batch --steps [{"command":"status","args":{}}] --continue-on-error"#, "batch"),
        ("approve-app Notes --mode always", "approve_app"),
        ("deny-app 1Password", "deny_app"),
        ("clear-app-approval Notes", "clear_app_approval"),
        ("abort --reason esc", "abort"),
    ];
    for (cmdline, expected_op) in computer_cases {
        let (op, args) = parse_computer(cmdline);
        assert_eq!(op, expected_op);
        match op.as_str() {
            "apps" => assert_eq!(args["include_installed"], true),
            "state" => {
                assert_eq!(args["query"], "Save");
                assert_eq!(args["max_depth"], 6);
                assert_eq!(args["max_nodes"], 300);
                assert_eq!(args["include_document_text"], true);
            }
            "screenshot" => {
                assert_eq!(args["app"], "Notes");
                assert_eq!(args["display_index"], 1);
                assert_eq!(args["all_displays"], true);
            }
            "launch_app" => assert_eq!(args["app"], "com.apple.Notes"),
            "mouse_move" => {
                assert_eq!(args["element_index"], 2);
                assert_eq!(args["x"], 100.0);
                assert_eq!(args["y"], 200.0);
                assert_eq!(args["dx"], 5.0);
                assert_eq!(args["dy"], -5.0);
                assert_eq!(args["relative"], true);
                assert_eq!(args["coordinate_space"], "image");
            }
            "window_manage" => {
                assert_eq!(args["window_id"], 9);
                assert_eq!(args["app"], "Safari");
                assert_eq!(args["focus"], true);
                assert_eq!(args["width"], 800.0);
                assert_eq!(args["height"], 600.0);
                assert_eq!(args["action"], "minimize");
            }
            "click" => {
                assert_eq!(args["prefer_ax"], false);
                assert_eq!(args["coordinate_space"], "image");
                assert_eq!(args["modifiers"], json!(["Super", "Shift"]));
                assert_eq!(args["duration_ms"], 120);
            }
            "select_text" => assert_eq!(args["selection_type"], "cursor_after"),
            "scroll" => {
                assert_eq!(args["unit"], "page");
                assert_eq!(args["pages"], 1.5);
            }
            "press_key" => {
                assert_eq!(args["duration_ms"], 150);
                assert_eq!(args["action"], "press");
            }
            "drag" => {
                assert_eq!(args["steps"], 10);
                assert_eq!(args["duration_ms"], 200);
                assert_eq!(args["coordinate_space"], "logical");
            }
            "drag_start" => {
                assert_eq!(args["x"], 10.0);
                assert_eq!(args["y"], 20.0);
                assert_eq!(args["coordinate_space"], "image");
                assert_eq!(args["modifiers"], json!(["Shift"]));
            }
            "drag_move" => {
                assert_eq!(args["x"], 30.0);
                assert_eq!(args["y"], 40.0);
                assert_eq!(args["steps"], 6);
                assert_eq!(args["duration_ms"], 150);
                assert_eq!(args["coordinate_space"], "image");
                assert_eq!(args["modifiers"], json!(["Shift"]));
            }
            "drag_end" => {
                assert_eq!(args["x"], 50.0);
                assert_eq!(args["y"], 60.0);
                assert_eq!(args["coordinate_space"], "image");
                assert_eq!(args["modifiers"], json!(["Shift"]));
            }
            "clipboard_set" => {
                assert_eq!(args["text"], "hello");
                assert_eq!(args["html"], "<b>hello</b>");
                assert_eq!(args["markdown"], "**hello**");
            }
            "paste" => {
                assert_eq!(args["html"], "<b>p</b>");
                assert_eq!(args["markdown"], "**p**");
            }
            "batch" => {
                assert_eq!(args["steps"], json!([{"command": "status", "args": {}}]));
                assert_eq!(args["stop_on_error"], false);
            }
            "approve_app" => {
                assert_eq!(args["app"], "Notes");
                assert_eq!(args["mode"], "always");
            }
            "clear_app_approval" => assert_eq!(args["app"], "Notes"),
            _ => {}
        }
    }
    let (batch_default_op, batch_default_args) =
        parse_computer(r#"batch --steps [{"command":"status"}]"#);
    assert_eq!(batch_default_op, "batch");
    assert_eq!(batch_default_args["stop_on_error"], true);

    let (approve_default_op, approve_default_args) = parse_computer("approve-app Safari");
    assert_eq!(approve_default_op, "approve_app");
    assert_eq!(approve_default_args["app"], "Safari");
    assert_eq!(approve_default_args["mode"], "session");

    let browser_cases = [
        ("status", "status"),
        ("launch --url https://example.com", "launch"),
        ("tabs --claimed-only", "tabs"),
        ("profiles", "profiles"),
        ("claim-tab t1", "claim_tab"),
        ("release-tab t1", "release_tab"),
        ("finalize-tabs", "finalize_tabs"),
        ("open-tab https://example.com", "open_tab"),
        ("close-tab t1", "close_tab"),
        ("activate-tab t1", "activate_tab"),
        ("navigate https://example.com --tab-id t1 --wait-until domcontentloaded --timeout-ms 5000", "navigate"),
        ("back --tab-id t1", "back"),
        ("forward --tab-id t1", "forward"),
        ("history --scope browser --query github --limit 25 --tab-id t1", "history"),
        ("reload --ignore-cache --wait-until load --tab-id t1", "reload"),
        ("set-viewport --width 390 --height 844 --device-scale-factor 3 --mobile --color-scheme dark --reset --tab-id t1", "set_viewport"),
        ("print-pdf --landscape --no-background --paper-width 8.5 --paper-height 11 --output out.pdf --tab-id t1", "print_pdf"),
        ("state --tab-id t1 --include-screenshot --query submit --max-depth 8 --max-nodes 500", "state"),
        ("extract-content --selector article --max-chars 4000 --full-page --tab-id t1", "extract_content"),
        ("downloads --download-dir ./dl --wait-ms 2500 --tab-id t1", "downloads"),
        ("cookies --action set --name sid --value abc --url https://example.com --domain example.com --tab-id t1", "cookies"),
        ("storage --kind session --action set --key theme --value dark --tab-id t1", "storage"),
        ("screenshot --tab-id t1 --full-page", "screenshot"),
        ("click --element-index 2 --selector #go --force", "click"),
        ("type-text hi --selector #q", "type_text"),
        ("select-text --selector #q --text term --prefix pre --suffix tail --selection-type cursor_after --tab-id page", "select_text"),
        ("set-value --selector #q --value v --force", "set_value"),
        ("hover --selector .menu --tab-id t1 --force", "hover"),
        ("drag --from-selector #a --to-selector #b --steps 8 --duration-ms 250", "drag"),
        ("select-option --selector select#city --value sg --force", "select_option"),
        ("upload-file --selector input[type=file] --files a.txt b.txt", "upload_file"),
        ("handle-dialog --dismiss --prompt-text ok", "handle_dialog"),
        ("wait-for --selector #done --text Ready --network-idle --timeout-ms 3000", "wait_for"),
        ("wait-for-response --url-pattern /api/items --status 200 --include-body --timeout-ms 4000 --tab-id t1", "wait_for_response"),
        ("console --level error --clear --tab-id t1", "console"),
        ("press-key Return", "press_key"),
        ("scroll --direction up --amount 200 --x 10 --y 20", "scroll"),
        ("eval 1+1", "eval"),
        (r#"batch --steps [{"command":"tabs","args":{}}] --continue-on-error"#, "batch"),
        (r#"cdp Page.reload --params {"ignoreCache":true} --tab-id t1"#, "cdp"),
    ];
    for (cmdline, expected_op) in browser_cases {
        let (op, args) = parse_browser(cmdline);
        assert_eq!(op, expected_op);
        assert_eq!(args["endpoint"], "http://127.0.0.1:9222");
        match op.as_str() {
            "tabs" => assert_eq!(args["claimed_only"], true),
            "select_text" => {
                assert_eq!(args["selector"], "#q");
                assert_eq!(args["prefix"], "pre");
                assert_eq!(args["suffix"], "tail");
                assert_eq!(args["selection_type"], "cursor_after");
                assert_eq!(args["tab_id"], "page");
            }
            "claim_tab" | "release_tab" => assert_eq!(args["tab_id"], "t1"),
            "activate_tab" => assert_eq!(args["tab_id"], "t1"),
            "back" | "forward" => assert_eq!(args["tab_id"], "t1"),
            "history" => {
                assert_eq!(args["scope"], "browser");
                assert_eq!(args["query"], "github");
                assert_eq!(args["limit"], 25);
                assert_eq!(args["tab_id"], "t1");
            }
            "reload" => {
                assert_eq!(args["ignore_cache"], true);
                assert_eq!(args["wait_until"], "load");
                assert_eq!(args["tab_id"], "t1");
            }
            "set_viewport" => {
                assert_eq!(args["width"], 390);
                assert_eq!(args["height"], 844);
                assert_eq!(args["device_scale_factor"], 3.0);
                assert_eq!(args["mobile"], true);
                assert_eq!(args["color_scheme"], "dark");
                assert_eq!(args["reset"], true);
                assert_eq!(args["tab_id"], "t1");
            }
            "print_pdf" => {
                assert_eq!(args["landscape"], true);
                assert_eq!(args["print_background"], false);
                assert_eq!(args["paper_width"], 8.5);
                assert_eq!(args["paper_height"], 11.0);
                assert_eq!(args["tab_id"], "t1");
            }
            "navigate" => {
                assert_eq!(args["wait_until"], "domcontentloaded");
                assert_eq!(args["timeout_ms"], 5000);
            }
            "state" => {
                assert_eq!(args["query"], "submit");
                assert_eq!(args["max_depth"], 8);
                assert_eq!(args["max_nodes"], 500);
            }
            "extract_content" => {
                assert_eq!(args["selector"], "article");
                assert_eq!(args["max_chars"], 4000);
                assert_eq!(args["full_page"], true);
                assert_eq!(args["tab_id"], "t1");
            }
            "downloads" => {
                assert_eq!(args["download_dir"], "./dl");
                assert_eq!(args["wait_ms"], 2500);
                assert_eq!(args["tab_id"], "t1");
            }
            "cookies" => {
                assert_eq!(args["action"], "set");
                assert_eq!(args["name"], "sid");
                assert_eq!(args["value"], "abc");
                assert_eq!(args["url"], "https://example.com");
                assert_eq!(args["domain"], "example.com");
                assert_eq!(args["tab_id"], "t1");
            }
            "storage" => {
                assert_eq!(args["kind"], "session");
                assert_eq!(args["action"], "set");
                assert_eq!(args["key"], "theme");
                assert_eq!(args["value"], "dark");
                assert_eq!(args["tab_id"], "t1");
            }
            "click" | "hover" | "select_option" => assert_eq!(args["force"], true),
            "set_value" => {
                assert_eq!(args["selector"], "#q");
                assert_eq!(args["value"], "v");
                assert_eq!(args["force"], true);
            }
            "upload_file" => assert_eq!(args["files"], json!(["a.txt", "b.txt"])),
            "handle_dialog" => {
                assert_eq!(args["accept"], false);
                assert_eq!(args["prompt_text"], "ok");
            }
            "wait_for" => {
                assert_eq!(args["network_idle"], true);
                assert_eq!(args["timeout_ms"], 3000);
            }
            "wait_for_response" => {
                assert_eq!(args["url_pattern"], "/api/items");
                assert_eq!(args["status"], 200);
                assert_eq!(args["include_body"], true);
                assert_eq!(args["timeout_ms"], 4000);
                assert_eq!(args["tab_id"], "t1");
            }
            "console" => {
                assert_eq!(args["level"], "error");
                assert_eq!(args["clear"], true);
            }
            "batch" => {
                assert_eq!(args["steps"], json!([{"command": "tabs", "args": {}}]));
                assert_eq!(args["stop_on_error"], false);
            }
            _ => {}
        }
    }

    let (_, ec_default) = parse_browser("extract-content");
    assert_eq!(ec_default["full_page"], false);

    // BUG-02 & BUG-04 CLI flags: `--all` on cookies and `--include-snapshot` on browser/computer state.
    let (_, ck_default) = parse_browser("cookies --action clear");
    assert_eq!(ck_default["all"], false);
    let (_, ck_all) = parse_browser("cookies --action clear --all");
    assert_eq!(ck_all["all"], true);
    let (_, bst_default) = parse_browser("state --tab-id t1");
    assert!(bst_default.get("include_snapshot").is_none());
    let (_, bst_snap) = parse_browser("state --tab-id t1 --include-snapshot");
    assert_eq!(bst_snap["include_snapshot"], true);
    let (_, cst_default) = parse_computer("state --app Notes");
    assert!(cst_default.get("include_snapshot").is_none());
    let (_, cst_snap) = parse_computer("state --app Notes --include-snapshot");
    assert_eq!(cst_snap["include_snapshot"], true);
    // BUG-11 & BUG-13 CLI flags: `--selector` on browser press-key and scroll.
    let (_, pk_sel) = parse_browser("press-key Enter --selector #key-input --tab-id t1");
    assert_eq!(pk_sel["key"], "Enter");
    assert_eq!(pk_sel["selector"], "#key-input");
    let (_, sc_sel) = parse_browser("scroll --selector #scroll-box --direction right --amount 150");
    assert_eq!(sc_sel["selector"], "#scroll-box");
    assert_eq!(sc_sel["direction"], "right");
    assert_eq!(sc_sel["amount"], 150.0);
    let (_, pdf_default) = parse_browser("print-pdf");
    assert_eq!(pdf_default["print_background"], true);
    let (_, hist_default) = parse_browser("history");
    assert!(hist_default["scope"].is_null());
    assert!(TestBrowserCli::try_parse_from(["browser", "history", "--scope", "bogus"]).is_err());

    assert!(TestComputerCli::try_parse_from(["computer", "batch", "--steps", "{bad"]).is_err());
    assert!(TestComputerCli::try_parse_from(["computer", "batch", "--steps", "{}"]).is_err());
    assert!(TestBrowserCli::try_parse_from(["browser", "batch", "--steps", "{bad"]).is_err());
    assert!(build_browser_remote_args(
        &RemoteBrowserAction::Batch(Box::new(AutomationBatchArgs {
            steps: "{bad".to_string(),
            stop_on_error: true,
            continue_on_error: false,
        })),
        None
    )
    .is_err());
    assert!(build_browser_remote_args(
        &RemoteBrowserAction::Batch(Box::new(AutomationBatchArgs {
            steps: r#"{"not":"array"}"#.to_string(),
            stop_on_error: true,
            continue_on_error: false,
        })),
        None
    )
    .is_err());

    assert!(build_browser_remote_args(
        &RemoteBrowserAction::Cdp(Box::new(BrowserCdpArgs {
            method: "Page.reload".to_string(),
            params: "{bad".to_string(),
            tab_id: None,
        })),
        None
    )
    .is_err());

    let (_, png_shot) = parse_computer("screenshot --app Notes --output /tmp/shot.png");
    assert_eq!(png_shot["app"], "Notes");
    assert_eq!(png_shot["format"], "png");
    let (_, jpg_shot) = parse_computer("screenshot --app Notes --output /tmp/shot.jpg");
    assert_eq!(jpg_shot["format"], "jpeg");
    let (_, explicit_fmt) =
        parse_computer("screenshot --app Notes --format png --output /tmp/shot.bin");
    assert_eq!(explicit_fmt["format"], "png");

    let dir = tempdir().unwrap();
    let shot_path = dir.path().join("shot.png");
    let mut shot_val = json!({"data_base64": "aGVsbG8=", "mime_type": "image/png"});
    write_screenshot_if_present(&mut shot_val, shot_path.to_str().unwrap()).expect("write png");
    assert_eq!(std::fs::read(&shot_path).unwrap(), b"hello");
    assert!(shot_val.get("data_base64").is_none());
    assert_eq!(shot_val["saved_to"], shot_path.to_str().unwrap());
    assert_eq!(shot_val["byte_length"], 5);

    let pdf_path = dir.path().join("page.pdf");
    let mut pdf_val = json!({"mime_type": "application/pdf", "data_base64": "JVBERi0xLjQK"});
    write_browser_action_output_if_present(
        &RemoteBrowserAction::PrintPdf(Box::new(BrowserPrintPdfArgs {
            landscape: false,
            no_background: false,
            paper_width: None,
            paper_height: None,
            output: Some(pdf_path.to_str().unwrap().to_string()),
            tab_id: None,
        })),
        &mut pdf_val,
    )
    .expect("write pdf");
    assert_eq!(std::fs::read(&pdf_path).unwrap(), b"%PDF-1.4\n");
    assert!(pdf_val.get("data_base64").is_none());
    assert_eq!(pdf_val["saved_to"], pdf_path.to_str().unwrap());
    assert_eq!(pdf_val["byte_length"], 9);
}

#[tokio::test]
async fn format_doctor_report_and_startup_hint_work() {
    use super::extra_tests::ScopedEnvVar;
    // The other setup tests also override dry-run mode. Serialize their
    // changes so this test never opens the real helper or settings.
    let _lock = crate::TEST_ENV_LOCK.lock().await;
    let dir = tempdir().unwrap();
    let mgr = AutomationManager::new(dir.path().to_path_buf(), None);
    let report = mgr.status_report().await;
    let text = format_doctor_report(&report);
    assert!(text.contains("Bifrost Remote Automation Doctor"));
    assert!(text.contains("Browser Use (CDP)"));
    assert!(text.contains("Local Coding Agents (MCP):"));

    {
        let _disable = ScopedEnvVar::set(DISABLE_AUTOMATION_PROMPT_ENV, "1");
        print_startup_automation_hint(dir.path());
    }
    let _dry_open = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
    handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            open: true,
            dismiss: true,
            json: true,
            ..Default::default()
        },
    )
    .await
    .expect("setup dismiss");
    handle_remote_setup_in(
        dir.path(),
        &RemoteSetupArgs {
            reset_onboarding: true,
            json: false,
            ..Default::default()
        },
    )
    .await
    .expect("setup reset");

    handle_remote_doctor_in(dir.path(), &RemoteDoctorArgs { json: true })
        .await
        .expect("doctor json");
    handle_remote_doctor_in(dir.path(), &RemoteDoctorArgs { json: false })
        .await
        .expect("doctor text");

    handle_local_computer_in(
        dir.path(),
        &RemoteComputerArgs {
            local: true,
            action: RemoteComputerAction::Status { verbose: false },
        },
    )
    .await
    .expect("local computer status");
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
}

#[test]
fn build_computer_remote_args_forwards_region_max_width_menu_bar_and_scroll_space() {
    let (op, state_payload) =
        build_computer_remote_args(&RemoteComputerAction::State(Box::new(ComputerStateArgs {
            app: Some("Calculator".into()),
            pid: None,
            disable_diff: false,
            include_screenshot: false,
            window_id: None,
            query: None,
            max_depth: None,
            max_nodes: None,
            include_document_text: false,
            include_snapshot: false,
            include_menu_bar: true,
            interactive_only: false,
        })));
    assert_eq!(op, "state");
    assert_eq!(state_payload["include_menu_bar"], true);

    let (op, shot_payload) = build_computer_remote_args(&RemoteComputerAction::Screenshot(
        Box::new(ComputerScreenshotArgs {
            window_id: None,
            app: None,
            display_index: Some(1),
            all_displays: false,
            format: Some("png".into()),
            region: Some("10,20,300,200".into()),
            max_width: Some(2560),
            output: Some("out.png".into()),
        }),
    ));
    assert_eq!(op, "screenshot");
    assert_eq!(shot_payload["region"], "10,20,300,200");
    assert_eq!(shot_payload["max_width"], 2560);

    let (op, scroll_payload) = build_computer_remote_args(&RemoteComputerAction::Scroll(Box::new(
        ComputerScrollArgs {
            direction: "down".into(),
            amount: 4,
            element_index: None,
            x: Some(1100.0),
            y: Some(350.0),
            unit: Some("line".into()),
            pages: None,
            coordinate_space: Some("logical".into()),
            app: Some("TextEdit".into()),
        },
    )));
    assert_eq!(op, "scroll");
    assert_eq!(scroll_payload["coordinate_space"], "logical");
    assert_eq!(scroll_payload["app"], "TextEdit");
}

#[test]
fn build_browser_remote_args_forwards_dispatch_key_events_and_screenshot_region_max_width() {
    use crate::cli::Cli;
    use clap::Parser;

    // 1. Default browser type-text omits dispatch_key_events
    let cli_default = Cli::try_parse_from([
        "bifrost",
        "browser",
        "type-text",
        "hello",
        "--selector",
        "#q",
    ])
    .expect("parse default type-text");
    let Some(crate::cli::Commands::Browser(b_default)) = cli_default.command else {
        panic!("expected Browser command");
    };
    let (op, payload) = build_browser_remote_args(&b_default.action, None).unwrap();
    assert_eq!(op, "type_text");
    assert_eq!(payload["text"], "hello");
    assert!(payload.get("dispatch_key_events").is_none());

    // 2. Explicit --dispatch-key-events forwards dispatch_key_events: true
    let cli_keys = Cli::try_parse_from([
        "bifrost",
        "browser",
        "type-text",
        "ls -la",
        "--selector",
        "#term",
        "--dispatch-key-events",
    ])
    .expect("parse dispatch-key-events");
    let Some(crate::cli::Commands::Browser(b_keys)) = cli_keys.command else {
        panic!("expected Browser command");
    };
    let (op, payload) = build_browser_remote_args(&b_keys.action, None).unwrap();
    assert_eq!(op, "type_text");
    assert_eq!(payload["dispatch_key_events"], true);
    assert_eq!(payload["selector"], "#term");

    // 3. Browser screenshot forwards --max-width and --region
    let cli_shot = Cli::try_parse_from([
        "bifrost",
        "browser",
        "screenshot",
        "--max-width",
        "1920",
        "--region",
        "100,200,320,240",
    ])
    .expect("parse browser screenshot");
    let Some(crate::cli::Commands::Browser(b_shot)) = cli_shot.command else {
        panic!("expected Browser command");
    };
    let (op, payload) = build_browser_remote_args(&b_shot.action, None).unwrap();
    assert_eq!(op, "screenshot");
    assert_eq!(payload["max_width"], 1920);
    assert_eq!(payload["region"], "100,200,320,240");
}

#[test]
fn cli_supports_device_alias_interactive_only_snapshot_id_browser_coordinate_space_and_positive_flags(
) {
    crate::run_with_large_stack(check_device_alias_and_flags);
}

fn check_device_alias_and_flags() {
    use crate::cli::{Cli, Commands};
    use clap::Parser;

    // --device alias across computer, browser, repl, mcp, and remote
    let c = Cli::try_parse_from([
        "bifrost",
        "computer",
        "--device",
        "mac-1",
        "state",
        "--interactive-only",
    ])
    .unwrap();
    match c.command {
        Some(Commands::Computer(args)) => {
            assert_eq!(args.target.as_deref(), Some("mac-1"));
            let (op, payload) = build_computer_remote_args(&args.action);
            assert_eq!(op, "state");
            assert_eq!(payload["interactive_only"], true);
        }
        _ => panic!("expected Computer"),
    }

    let c2 = Cli::try_parse_from([
        "bifrost",
        "computer",
        "click",
        "--element-index",
        "3",
        "--snapshot-id",
        "cs_9",
        "--prefer-ax",
        "false",
    ])
    .unwrap();
    match c2.command {
        Some(Commands::Computer(args)) => {
            let (op, payload) = build_computer_remote_args(&args.action);
            assert_eq!(op, "click");
            assert_eq!(payload["snapshot_id"], "cs_9");
            assert_eq!(payload["prefer_ax"], false);
        }
        _ => panic!("expected Computer"),
    }

    let b1 = Cli::try_parse_from([
        "bifrost",
        "browser",
        "--device",
        "mac-2",
        "state",
        "--interactive-only",
    ])
    .unwrap();
    match b1.command {
        Some(Commands::Browser(args)) => {
            assert_eq!(args.target.as_deref(), Some("mac-2"));
            let (op, payload) = build_browser_remote_args(&args.action, None).unwrap();
            assert_eq!(op, "state");
            assert_eq!(payload["interactive_only"], true);
        }
        _ => panic!("expected Browser"),
    }

    let b2 = Cli::try_parse_from([
        "bifrost",
        "browser",
        "click",
        "--x",
        "100",
        "--y",
        "200",
        "--coordinate-space",
        "image",
        "--screenshot-id",
        "bs_4",
        "--snapshot-id",
        "bs_snap_4",
    ])
    .unwrap();
    match b2.command {
        Some(Commands::Browser(args)) => {
            let (op, payload) = build_browser_remote_args(&args.action, None).unwrap();
            assert_eq!(op, "click");
            assert_eq!(payload["coordinate_space"], "image");
            assert_eq!(payload["screenshot_id"], "bs_4");
            assert_eq!(payload["snapshot_id"], "bs_snap_4");
        }
        _ => panic!("expected Browser"),
    }

    let b3 =
        Cli::try_parse_from(["bifrost", "browser", "handle-dialog", "--accept", "false"]).unwrap();
    match b3.command {
        Some(Commands::Browser(args)) => {
            let (op, payload) = build_browser_remote_args(&args.action, None).unwrap();
            assert_eq!(op, "handle_dialog");
            assert_eq!(payload["accept"], false);
        }
        _ => panic!("expected Browser"),
    }

    let m = Cli::try_parse_from(["bifrost", "mcp", "--device", "mac-3"]).unwrap();
    match m.command {
        Some(Commands::Mcp(args)) => {
            assert_eq!(args.mode, "repl");
            assert_eq!(args.target.as_deref(), Some("mac-3"));
        }
        _ => panic!("expected Mcp"),
    }

    let r =
        Cli::try_parse_from(["bifrost", "remote", "--device", "mac-4", "conn", "status"]).unwrap();
    match r.command {
        Some(Commands::Remote { client_id, .. }) => {
            assert_eq!(client_id.as_deref(), Some("mac-4"));
        }
        _ => panic!("expected Remote"),
    }

    for (sub_args, expected_op) in [
        (
            vec![
                "bifrost",
                "browser",
                "hover",
                "--x",
                "10",
                "--y",
                "20",
                "--coordinate-space",
                "image",
                "--screenshot-id",
                "bs_5",
                "--snapshot-id",
                "bs_snap_5",
            ],
            "hover",
        ),
        (
            vec![
                "bifrost",
                "browser",
                "drag",
                "--from-x",
                "1",
                "--from-y",
                "2",
                "--to-x",
                "3",
                "--to-y",
                "4",
                "--coordinate-space",
                "document",
                "--screenshot-id",
                "bs_6",
                "--snapshot-id",
                "bs_snap_6",
            ],
            "drag",
        ),
        (
            vec![
                "bifrost",
                "browser",
                "scroll",
                "--x",
                "5",
                "--y",
                "6",
                "--coordinate-space",
                "image",
                "--screenshot-id",
                "bs_7",
                "--snapshot-id",
                "bs_snap_7",
            ],
            "scroll",
        ),
    ] {
        let parsed = Cli::try_parse_from(sub_args).unwrap();
        match parsed.command {
            Some(Commands::Browser(args)) => {
                let (op, payload) = build_browser_remote_args(&args.action, None).unwrap();
                assert_eq!(op, expected_op);
                assert!(payload["snapshot_id"].is_string());
                assert!(payload["coordinate_space"].is_string());
                assert!(payload["screenshot_id"].is_string());
            }
            _ => panic!("expected Browser"),
        }
    }
}

#[test]
fn cli_accepts_device_target_and_client_id_uniformly_across_all_surfaces() {
    use crate::cli::{Cli, Commands};
    use clap::Parser;
    for flag in ["--device", "--target", "--client-id"] {
        let p_remote =
            Cli::try_parse_from(["bifrost", "remote", flag, "mac-mini", "conn", "status"])
                .unwrap_or_else(|e| panic!("remote {flag}: {e}"));
        match p_remote.command {
            Some(Commands::Remote { client_id, .. }) => {
                assert_eq!(client_id.as_deref(), Some("mac-mini"))
            }
            _ => panic!("expected Remote for {flag}"),
        }

        let p_comp = Cli::try_parse_from(["bifrost", "computer", flag, "mac-mini", "status"])
            .unwrap_or_else(|e| panic!("computer {flag}: {e}"));
        match p_comp.command {
            Some(Commands::Computer(args)) => assert_eq!(args.target.as_deref(), Some("mac-mini")),
            _ => panic!("expected Computer for {flag}"),
        }

        let p_br = Cli::try_parse_from(["bifrost", "browser", flag, "mac-mini", "status"])
            .unwrap_or_else(|e| panic!("browser {flag}: {e}"));
        match p_br.command {
            Some(Commands::Browser(args)) => assert_eq!(args.target.as_deref(), Some("mac-mini")),
            _ => panic!("expected Browser for {flag}"),
        }

        let p_repl = Cli::try_parse_from(["bifrost", "repl", flag, "mac-mini", "--code", "1+1"])
            .unwrap_or_else(|e| panic!("repl {flag}: {e}"));
        match p_repl.command {
            Some(Commands::Repl(args)) => assert_eq!(args.target.as_deref(), Some("mac-mini")),
            _ => panic!("expected Repl for {flag}"),
        }

        let p_mcp = Cli::try_parse_from(["bifrost", "mcp", flag, "mac-mini"])
            .unwrap_or_else(|e| panic!("mcp {flag}: {e}"));
        match p_mcp.command {
            Some(Commands::Mcp(args)) => assert_eq!(args.target.as_deref(), Some("mac-mini")),
            _ => panic!("expected Mcp for {flag}"),
        }

        let p_rmcp = Cli::try_parse_from(["bifrost", "remote", "mcp", flag, "mac-mini"])
            .unwrap_or_else(|e| panic!("remote mcp {flag}: {e}"));
        match p_rmcp.command {
            Some(Commands::Remote { client_id, .. }) => {
                assert_eq!(client_id.as_deref(), Some("mac-mini"))
            }
            _ => panic!("expected Remote Mcp for {flag}"),
        }
    }
}

#[test]
fn browser_launch_cli_defaults_to_default_profile_and_supports_isolated_opt_in() {
    let parse_argv = |argv: &[&str]| -> (String, Value) {
        let mut full = vec!["browser"];
        full.extend_from_slice(argv);
        let parsed = TestBrowserCli::try_parse_from(full).expect("parse browser cli");
        build_browser_remote_args(&parsed.args.action, parsed.args.endpoint.as_deref())
            .expect("build browser args")
    };

    let (op_default, args_default) = parse_argv(&["launch", "--url", "https://example.com"]);
    assert_eq!(op_default, "launch");
    assert_eq!(args_default["url"], "https://example.com");
    assert!(args_default.get("isolated_profile").is_none());
    assert!(args_default.get("profile_dir").is_none());

    let (op_named, args_named) = parse_argv(&["launch", "--profile-directory", "Profile 1"]);
    assert_eq!(op_named, "launch");
    assert_eq!(args_named["profile_directory"], "Profile 1");
    assert!(args_named.get("isolated_profile").is_none());

    let clean_dir = std::env::temp_dir().join("clean-bua").display().to_string();
    let (op_iso, args_iso) = parse_argv(&[
        "launch",
        "--isolated-profile",
        "--profile-dir",
        &clean_dir,
        "--url",
        "https://example.com",
    ]);
    assert_eq!(op_iso, "launch");
    assert_eq!(args_iso["isolated_profile"], true);
    assert_eq!(args_iso["profile_dir"], clean_dir);

    let (op_alias, args_alias) = parse_argv(&["launch", "--isolated"]);
    assert_eq!(op_alias, "launch");
    assert_eq!(args_alias["isolated_profile"], true);
}

#[test]
fn browser_devtools_subcommands_build_expected_payloads() {
    let parse_argv = |argv: &[&str]| {
        let mut full = vec!["browser"];
        full.extend_from_slice(argv);
        let parsed = TestBrowserCli::try_parse_from(full).expect("parse browser cli");
        build_browser_remote_args(&parsed.args.action, parsed.args.endpoint.as_deref())
            .expect("build browser args")
    };

    let (op, args) = parse_argv(&[
        "network",
        "--failed-only",
        "--status",
        "5xx",
        "--url-pattern",
        "/api/",
        "--resource-type",
        "fetch",
        "--method",
        "POST",
        "--limit",
        "20",
        "--cursor",
        "5",
    ]);
    assert_eq!(op, "network");
    assert_eq!(args["failed_only"], true);
    assert_eq!(args["status"], "5xx");
    assert_eq!(args["url_pattern"], "/api/");
    assert_eq!(args["limit"], 20);
    assert_eq!(args["cursor"], 5);

    let (op, args) = parse_argv(&["network-detail", "req-9", "--max-bytes", "4096"]);
    assert_eq!(op, "network_detail");
    assert_eq!(args["request_id"], "req-9");
    assert_eq!(args["include_body"], true);
    assert_eq!(args["max_bytes"], 4096);

    let (op, args) = parse_argv(&[
        "inspect-style",
        "--selector",
        "#hero",
        "--properties",
        "display,color",
        "--snapshot-id",
        "snap-1",
    ]);
    assert_eq!(op, "inspect_style");
    assert_eq!(args["selector"], "#hero");
    assert_eq!(args["snapshot_id"], "snap-1");
    assert_eq!(args["properties"], serde_json::json!(["display", "color"]));

    let (op, args) = parse_argv(&["diagnose", "--limit", "5"]);
    assert_eq!(op, "diagnose");
    assert_eq!(args["limit"], 5);

    let (op, args) = parse_argv(&["perf", "--top-n", "8"]);
    assert_eq!(op, "perf");
    assert_eq!(args["top_n"], 8);

    let (op, args) = parse_argv(&[
        "emulate",
        "--network",
        "slow_3g",
        "--cpu-throttle",
        "4",
        "--media",
        "print",
        "--reduced-motion",
        "reduce",
    ]);
    assert_eq!(op, "emulate");
    assert_eq!(args["network"], "slow_3g");
    assert_eq!(args["cpu_throttle"], 4.0);
    assert_eq!(args["media"], "print");
    assert_eq!(args["reduced_motion"], "reduce");

    let (op, args) = parse_argv(&[
        "console",
        "--level",
        "error",
        "--query",
        "TypeError",
        "--limit",
        "10",
    ]);
    assert_eq!(op, "console");
    assert_eq!(args["level"], "error");
    assert_eq!(args["query"], "TypeError");
    assert_eq!(args["limit"], 10);
}
