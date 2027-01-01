use super::*;

#[cfg(unix)]
#[test]
fn app_owned_upgrade_persists_cli_failure_before_touching_the_app() {
    use std::os::unix::fs::PermissionsExt;

    const CHILD_ENV: &str = "BIFROST_TEST_APP_CLI_FAILURE_CHILD";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = Command::new(std::env::current_exe().expect("current test executable"))
            .args([
                "--exact",
                "commands::app::tests::install_failures::app_owned_upgrade_persists_cli_failure_before_touching_the_app",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .status()
            .expect("spawn isolated App CLI failure test");
        assert!(status.success());
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let bin = temp.path().join("bin");
    let data = temp.path().join("data");
    fs::create_dir_all(&bin).expect("create bin");
    let cli = bin.join("bifrost");
    fs::write(&cli, "#!/bin/sh\nexit 7\n").expect("write failing CLI");
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).expect("chmod CLI");
    std::env::set_var("PATH", &bin);
    std::env::set_var("BIFROST_INSTALL_DIR", &bin);
    std::env::set_var("BIFROST_DATA_DIR", &data);

    // The CLI failure must be reached after successful package preflight.
    let contents = temp.path().join(MACOS_APP_BUNDLE).join("Contents");
    fs::create_dir_all(&contents).unwrap();
    fs::write(contents.join("Info.plist"),
        r#"<plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.0.156</string></dict></plist>"#).unwrap();

    let error = install_or_upgrade_app(AppInstallRequest {
        operation: AppOperation::Upgrade,
        package: Some(temp.path().join(MACOS_APP_BUNDLE)),
        app_dir: Some(temp.path().join("install")),
        version: Some("0.0.156".to_string()),
        include_cli: true,
        source: Some("desktop".to_string()),
        dry_run: false,
        yes: true,
    })
    .expect_err("CLI failure aborts App-owned transaction");
    assert!(error.to_string().contains("status"));
    let progress = bifrost_core::upgrade_progress::read_progress(&data);
    assert_eq!(progress.phase, UpgradePhase::Failed);
    assert!(progress
        .error
        .as_deref()
        .is_some_and(|error| error.contains("status")));
    assert!(!temp.path().join("install").exists());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn unsupported_native_installers_fail_without_mutating_the_target() {
    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join(MACOS_APP_BUNDLE);
    let dmg = temp.path().join("bifrost.dmg");
    fs::write(&dmg, "fake").expect("write dmg");
    let error = install_desktop_package(
        &dmg,
        temp.path(),
        &target,
        "0.0.156",
        CALLER_MANAGED_PROGRESS_SOURCE,
    )
    .expect_err("non-macOS host rejects dmg");
    assert!(error.to_string().contains("only be installed on macOS"));
    assert!(!target.exists());
}

#[cfg(not(target_os = "windows"))]
#[test]
fn unsupported_windows_installers_fail_without_mutating_the_target() {
    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("bifrost-desktop.exe");
    for extension in ["exe", "msi"] {
        let package = temp.path().join(format!("bifrost.{extension}"));
        fs::write(&package, "fake").expect("write package");
        let error = install_desktop_package(
            &package,
            temp.path(),
            &target,
            "0.0.156",
            CALLER_MANAGED_PROGRESS_SOURCE,
        )
        .expect_err("non-Windows host rejects Windows installer");
        assert!(error.to_string().contains("only be installed on Windows"));
    }
    assert!(!target.exists());
}

#[test]
fn app_upgrade_lock_errors_and_restart_override_are_reported() {
    let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
    const CHILD_ENV: &str = "BIFROST_TEST_APP_UPGRADE_LOCK_ERROR_CHILD";
    const TEST_NAME: &str = "commands::app::tests::install_failures::app_upgrade_lock_errors_and_restart_override_are_reported";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let temp = tempfile::tempdir().expect("tempdir");
        let invalid_parent = temp.path().join("not-a-directory");
        fs::write(&invalid_parent, "file").expect("write invalid data parent");
        let status = Command::new(std::env::current_exe().expect("current test executable"))
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env("BIFROST_DATA_DIR", invalid_parent.join("data"))
            .status()
            .expect("spawn isolated App upgrade lock test");
        assert!(status.success(), "isolated App upgrade lock test failed");
        return;
    }

    let previous_skip_restart = std::env::var_os("BIFROST_APP_SKIP_RESTART");

    let error = acquire_top_level_app_upgrade_lock("desktop", "0.0.156")
        .expect_err("invalid data directory must reject App upgrade ownership");
    assert!(error
        .to_string()
        .contains("Failed to acquire the cross-process upgrade lock"));

    std::env::remove_var("BIFROST_APP_SKIP_RESTART");
    assert!(!skip_desktop_restart());
    std::env::set_var("BIFROST_APP_SKIP_RESTART", "yes");
    assert!(skip_desktop_restart());
    std::env::set_var("BIFROST_APP_SKIP_RESTART", "no");
    assert!(!skip_desktop_restart());

    match previous_skip_restart {
        Some(value) => std::env::set_var("BIFROST_APP_SKIP_RESTART", value),
        None => std::env::remove_var("BIFROST_APP_SKIP_RESTART"),
    }
}

#[test]
fn caller_managed_upgrade_shuts_down_only_a_running_desktop() {
    assert!(should_shutdown_running_desktop_before_install(
        AppOperation::Upgrade,
        false,
        true,
    ));
    assert!(!should_shutdown_running_desktop_before_install(
        AppOperation::Upgrade,
        true,
        true,
    ));
    assert!(!should_shutdown_running_desktop_before_install(
        AppOperation::Upgrade,
        false,
        false,
    ));
    assert!(!should_shutdown_running_desktop_before_install(
        AppOperation::Install,
        false,
        true,
    ));
}

#[test]
fn desktop_shutdown_and_install_failure_orchestration_covers_all_outcomes() {
    let shutdowns = std::cell::Cell::new(0);
    let skipped =
        shutdown_running_desktop_before_install(AppOperation::Install, false, true, || {
            shutdowns.set(shutdowns.get() + 1);
            Ok(())
        })
        .expect("install does not stop an existing desktop");
    assert!(!skipped);
    assert_eq!(shutdowns.get(), 0);

    let stopped =
        shutdown_running_desktop_before_install(AppOperation::Upgrade, false, true, || {
            shutdowns.set(shutdowns.get() + 1);
            Ok(())
        })
        .expect("direct upgrade stops the existing desktop");
    assert!(stopped);
    assert_eq!(shutdowns.get(), 1);

    let shutdown_error =
        shutdown_running_desktop_before_install(AppOperation::Upgrade, false, true, || {
            Err(BifrostError::Config("shutdown failed".to_string()))
        })
        .expect_err("shutdown failure aborts the install");
    assert!(shutdown_error.to_string().contains("shutdown failed"));

    let app = Path::new("/tmp/Bifrost.app");
    let relaunches = std::cell::Cell::new(0);
    restore_desktop_on_install_failure(app, true, Ok(()), |_| {
        relaunches.set(relaunches.get() + 1);
        Ok(())
    })
    .expect("successful install does not need recovery");
    assert_eq!(relaunches.get(), 0);

    let install_error = restore_desktop_on_install_failure(
        app,
        true,
        Err(BifrostError::Config("install failed".to_string())),
        |path| {
            assert_eq!(path, app);
            relaunches.set(relaunches.get() + 1);
            Ok(())
        },
    )
    .expect_err("failed install returns the original error after recovery");
    assert!(install_error.to_string().contains("install failed"));
    assert_eq!(relaunches.get(), 1);
}

#[cfg(unix)]
#[test]
fn app_cli_version_probe_reports_nonzero_exit() {
    let error =
        read_installed_cli_version_with_timeout(Path::new("false"), Duration::from_secs(10))
            .expect_err("non-zero CLI version probe must fail");
    let message = error.to_string();
    assert!(
        message.contains("status"),
        "expected non-zero exit status error, got: {message}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn caller_managed_app_install_uses_copy_fallback_and_skips_desktop_restart() {
    use std::os::unix::fs::PermissionsExt;

    const CHILD_ENV: &str = "BIFROST_TEST_CALLER_MANAGED_APP_INSTALL_CHILD";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = Command::new(std::env::current_exe().expect("current test executable"))
            .args([
                "--exact",
                "commands::app::tests::install_failures::caller_managed_app_install_uses_copy_fallback_and_skips_desktop_restart",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .status()
            .expect("spawn isolated caller-managed App install test");
        assert!(status.success(), "isolated App install test failed");
        return;
    }

    let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
    let temp = tempfile::tempdir().expect("tempdir");
    let bin = temp.path().join("bin");
    fs::create_dir_all(&bin).expect("create bin");
    let ditto = bin.join("ditto");
    fs::write(&ditto, "#!/bin/sh\nexit 1\n").expect("write failing ditto");
    fs::set_permissions(&ditto, fs::Permissions::from_mode(0o755)).expect("chmod ditto");

    let source = temp.path().join("package").join(MACOS_APP_BUNDLE);
    let contents = source.join("Contents");
    fs::create_dir_all(&contents).expect("create package Contents");
    fs::write(
        contents.join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleShortVersionString</key><string>0.0.156</string>
</dict></plist>"#,
    )
    .expect("write package plist");

    let previous_path = std::env::var_os("PATH");
    let previous_data_dir = std::env::var_os("BIFROST_DATA_DIR");
    let previous_skip_restart = std::env::var_os("BIFROST_APP_SKIP_RESTART");
    std::env::set_var("PATH", &bin);
    std::env::set_var("BIFROST_DATA_DIR", temp.path().join("data"));
    std::env::set_var("BIFROST_APP_SKIP_RESTART", "1");

    let install_dir = temp.path().join("install");
    install_or_upgrade_app(AppInstallRequest {
        operation: AppOperation::Upgrade,
        package: Some(source),
        app_dir: Some(install_dir.clone()),
        version: Some("0.0.156".to_string()),
        include_cli: false,
        source: Some(CALLER_MANAGED_PROGRESS_SOURCE.to_string()),
        dry_run: false,
        yes: true,
    })
    .expect("caller-managed App install");
    assert!(installed_desktop_app_is_target_version(
        &install_dir.join(MACOS_APP_BUNDLE),
        "0.0.156"
    ));

    match previous_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }
    match previous_data_dir {
        Some(value) => std::env::set_var("BIFROST_DATA_DIR", value),
        None => std::env::remove_var("BIFROST_DATA_DIR"),
    }
    match previous_skip_restart {
        Some(value) => std::env::set_var("BIFROST_APP_SKIP_RESTART", value),
        None => std::env::remove_var("BIFROST_APP_SKIP_RESTART"),
    }
}

#[cfg(target_os = "macos")]
#[test]
fn invalid_dmg_exercises_native_installer_failure_without_mutating_target() {
    let temp = tempfile::tempdir().expect("tempdir");
    let package = temp.path().join("invalid.dmg");
    fs::write(&package, "not a dmg").expect("write invalid dmg");
    let target = temp.path().join(MACOS_APP_BUNDLE);

    let error = install_macos_dmg(
        &package,
        temp.path(),
        "0.0.156",
        CALLER_MANAGED_PROGRESS_SOURCE,
    )
    .expect_err("invalid dmg must fail to attach");
    assert!(error.to_string().contains("failed to attach dmg"));
    assert!(!target.exists());
}

#[test]
fn app_upgrade_entry_decision_guards_all_process_tree_and_package_cases() {
    use crate::commands::upgrade::process_tree::SelfTerminationRisk;

    let env_risk = SelfTerminationRisk::ExternalWorkerEnv;
    let core_risk = SelfTerminationRisk::TargetCoreAncestor { pid: 42 };

    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Install,
            false,
            false,
            false,
            true,
            false,
            Some(&core_risk)
        ),
        AppUpgradeEntryDecision::ProceedInline
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            true,
            false,
            false,
            true,
            false,
            Some(&core_risk)
        ),
        AppUpgradeEntryDecision::ProceedInline
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            false,
            false,
            true,
            true,
            Some(&core_risk)
        ),
        AppUpgradeEntryDecision::ProceedInline
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            false,
            false,
            true,
            false,
            None
        ),
        AppUpgradeEntryDecision::ProceedInline
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            false,
            false,
            false,
            false,
            Some(&core_risk)
        ),
        AppUpgradeEntryDecision::DelegateToAdmin
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            false,
            false,
            false,
            false,
            Some(&env_risk)
        ),
        AppUpgradeEntryDecision::DelegateToAdmin
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            true,
            true,
            false,
            false,
            Some(&core_risk)
        ),
        AppUpgradeEntryDecision::RejectInlineInProcessTree
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            false,
            true,
            false,
            false,
            Some(&core_risk)
        ),
        AppUpgradeEntryDecision::RejectInlineInProcessTree
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            true,
            true,
            true,
            false,
            Some(&env_risk)
        ),
        AppUpgradeEntryDecision::RejectInlineInProcessTree
    );
    assert_eq!(
        decide_app_upgrade_entry(
            AppOperation::Upgrade,
            false,
            true,
            true,
            false,
            false,
            Some(&env_risk)
        ),
        AppUpgradeEntryDecision::ProceedInline
    );

    assert!(should_defer_completed_progress_to_relaunched_desktop(
        true, false, true
    ));
    assert!(!should_defer_completed_progress_to_relaunched_desktop(
        false, false, true
    ));
    assert!(!should_defer_completed_progress_to_relaunched_desktop(
        true, true, true
    ));
    assert!(!should_defer_completed_progress_to_relaunched_desktop(
        true, false, false
    ));
}

#[test]
fn detached_exec_authorization_consumes_one_time_token_and_clears_env() {
    let _guard = crate::commands::UPGRADE_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let token = bifrost_core::upgrade_progress::issue_detached_upgrade_exec_token(temp.path())
        .expect("issue detached exec token");

    env::set_var(
        bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV,
        &token,
    );
    env::set_var(
        bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV,
        "1",
    );
    assert_eq!(
        consume_detached_upgrade_exec_authorization(temp.path()),
        (true, true)
    );
    assert!(env::var_os(bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV).is_none());
    assert!(env::var_os(bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV).is_none());

    // Forged flag without a valid token is rejected.
    env::set_var(
        bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV,
        &token,
    );
    env::set_var(
        bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV,
        "1",
    );
    assert_eq!(
        consume_detached_upgrade_exec_authorization(temp.path()),
        (false, false)
    );
}

#[test]
fn app_upgrade_delegates_from_ancestor_chain_without_env_marker_and_rejects_inline_package() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    const CHILD_ENV: &str = "BIFROST_TEST_APP_UPGRADE_ANCESTOR_CHILD";
    const TEST_NAME: &str =
        "commands::app::tests::install_failures::app_upgrade_delegates_from_ancestor_chain_without_env_marker_and_rejects_inline_package";

    if let Ok(mode) = env::var(CHILD_ENV) {
        let app_dir = PathBuf::from(env::var_os("BIFROST_APP_INSTALL_DIR").expect("app dir"));
        match mode.as_str() {
            "delegate" => {
                install_or_upgrade_app(AppInstallRequest {
                    operation: AppOperation::Upgrade,
                    package: None,
                    app_dir: None,
                    version: None,
                    include_cli: true,
                    source: None,
                    dry_run: false,
                    yes: true,
                })
                .expect("default app upgrade must delegate safely through parent Admin");
            }
            "reject-package" => {
                let pkg = app_dir.join("dummy.dmg");
                let error = install_or_upgrade_app(AppInstallRequest {
                    operation: AppOperation::Upgrade,
                    package: Some(pkg),
                    app_dir: None,
                    version: None,
                    include_cli: true,
                    source: None,
                    dry_run: false,
                    yes: true,
                })
                .expect_err("inline --package app upgrade inside target tree must fail closed");
                assert!(error.to_string().contains("terminate this process"));
            }
            "reject-custom-options" => {
                for req in [
                    AppInstallRequest {
                        operation: AppOperation::Upgrade,
                        package: None,
                        app_dir: None,
                        version: Some("99.0.1".to_string()),
                        include_cli: true,
                        source: None,
                        dry_run: false,
                        yes: true,
                    },
                    AppInstallRequest {
                        operation: AppOperation::Upgrade,
                        package: None,
                        app_dir: Some(app_dir.clone()),
                        version: None,
                        include_cli: true,
                        source: None,
                        dry_run: false,
                        yes: true,
                    },
                    AppInstallRequest {
                        operation: AppOperation::Upgrade,
                        package: None,
                        app_dir: None,
                        version: None,
                        include_cli: false,
                        source: None,
                        dry_run: false,
                        yes: true,
                    },
                ] {
                    let error = install_or_upgrade_app(req).expect_err(
                        "custom app upgrade options inside target tree must fail closed instead of being discarded",
                    );
                    assert!(error.to_string().contains("terminate this process"));
                }
            }
            other => panic!("unexpected child mode: {other}"),
        }
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("data");
    let app_dir = temp.path().join("apps");
    fs::create_dir_all(&data_dir).expect("create data dir");
    fs::create_dir_all(&app_dir).expect("create app dir");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Admin");
    let port = listener.local_addr().expect("mock Admin addr").port();
    let parent_pid = std::process::id();
    let fingerprint = bifrost_storage::data_dir_fingerprint_for(&data_dir);
    let mut runtime = crate::process::RuntimeInfo::new(
        parent_pid,
        port,
        None,
        Some("127.0.0.1".to_string()),
        crate::process::RuntimeStartMode::Desktop,
    );
    runtime.started_at_ms = None;
    fs::write(
        data_dir.join("runtime.json"),
        serde_json::to_string_pretty(&runtime).expect("encode runtime"),
    )
    .expect("write runtime");
    fs::write(data_dir.join("bifrost.pid"), parent_pid.to_string()).expect("write pid");

    let server_data_dir = data_dir.clone();
    let server = thread::spawn(move || {
        let overview = format!(
            r#"{{"server":{{"port":{port}}},"system":{{"pid":{parent_pid},"uptime_secs":1,"version":"test","data_dir_fingerprint":"{fingerprint}"}}}}"#
        );
        for (idx, (status, body)) in [
            ("200 OK", overview.as_str()),
            ("202 Accepted", r#"{"phase":"checking"}"#),
        ]
        .into_iter()
        .enumerate()
        {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut buf = [0_u8; 4096];
            let count = stream.read(&mut buf).expect("read request");
            let req = String::from_utf8_lossy(&buf[..count]).into_owned();
            if idx == 1 {
                let lower = req.to_ascii_lowercase();
                assert!(lower.starts_with("post /_bifrost/api/system/upgrade?channel=desktop "));
                let token = req
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("x-bifrost-desktop-upgrade-origin")
                            .then(|| v.trim().to_string())
                    })
                    .expect("desktop origin header");
                assert_eq!(
                    bifrost_core::upgrade_progress::consume_desktop_upgrade_origin_token_kind(
                        &server_data_dir,
                        &token
                    ),
                    Some(bifrost_core::upgrade_progress::DesktopUpgradeOriginKind::DetachedCli)
                );
            }
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(resp.as_bytes()).expect("write response");
        }
    });

    let status = Command::new(env::current_exe().expect("test exe"))
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, "delegate")
        .env("BIFROST_DATA_DIR", &data_dir)
        .env("BIFROST_APP_INSTALL_DIR", &app_dir)
        .env_remove(bifrost_core::EXTERNAL_CLI_WORKER_ENV)
        .status()
        .expect("spawn delegate child");
    server.join().expect("join mock Admin");
    assert!(status.success(), "app upgrade delegation child failed");

    let reject_status = Command::new(env::current_exe().expect("test exe"))
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, "reject-package")
        .env("BIFROST_DATA_DIR", &data_dir)
        .env("BIFROST_APP_INSTALL_DIR", &app_dir)
        .env_remove(bifrost_core::EXTERNAL_CLI_WORKER_ENV)
        .status()
        .expect("spawn reject child");
    assert!(
        reject_status.success(),
        "inline package rejection child failed"
    );

    let reject_custom_status = Command::new(env::current_exe().expect("test exe"))
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(CHILD_ENV, "reject-custom-options")
        .env("BIFROST_DATA_DIR", &data_dir)
        .env("BIFROST_APP_INSTALL_DIR", &app_dir)
        .env_remove(bifrost_core::EXTERNAL_CLI_WORKER_ENV)
        .status()
        .expect("spawn reject custom options child");
    assert!(
        reject_custom_status.success(),
        "custom options (--version/--app-dir/--no-cli) rejection child failed"
    );
}

#[cfg(unix)]
#[test]
fn app_upgrade_downloads_desktop_package_before_mutating_standalone_cli() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;

    const CHILD_ENV: &str = "BIFROST_TEST_APP_DOWNLOAD_BEFORE_CLI_CHILD";
    const TEST_NAME: &str =
        "commands::app::tests::install_failures::app_upgrade_downloads_desktop_package_before_mutating_standalone_cli";

    if env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = Command::new(env::current_exe().expect("test exe"))
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env_remove(bifrost_core::EXTERNAL_CLI_WORKER_ENV)
            .status()
            .expect("spawn isolated anti-split test");
        assert!(status.success(), "isolated anti-split test failed");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("data");
    let app_dir = temp.path().join("apps");
    let cli_dir = temp.path().join("bin");
    fs::create_dir_all(&data_dir).expect("data dir");
    fs::create_dir_all(&app_dir).expect("app dir");
    fs::create_dir_all(&cli_dir).expect("cli dir");

    let cli_marker = temp.path().join("cli-was-mutated");
    let fake_cli = cli_dir.join("bifrost");
    fs::write(
        &fake_cli,
        format!("#!/bin/sh\ntouch '{}'\nexit 0\n", cli_marker.display()),
    )
    .expect("write fake cli");
    fs::set_permissions(&fake_cli, fs::Permissions::from_mode(0o755)).expect("chmod");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 404 server");
    let port = listener.local_addr().expect("addr").port();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_server = std::sync::Arc::clone(&stop);
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            if stop_server.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            let mut buf = [0_u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found",
            );
        }
    });

    env::set_var("BIFROST_DATA_DIR", &data_dir);
    env::set_var("BIFROST_INSTALL_DIR", &cli_dir);
    env::set_var("BIFROST_UPGRADE_TEST_ALLOW_RELEASE_OVERRIDES", "1");
    env::set_var(
        "BIFROST_APP_UPGRADE_TEST_URL",
        format!("http://127.0.0.1:{port}/bifrost-desktop.dmg"),
    );
    env::remove_var("BIFROST_APP_UPGRADE_TEST_PACKAGE");

    let error = install_or_upgrade_app(AppInstallRequest {
        operation: AppOperation::Upgrade,
        package: None,
        app_dir: Some(app_dir),
        version: Some("99.0.1".to_string()),
        include_cli: true,
        source: Some("desktop".to_string()),
        dry_run: false,
        yes: true,
    })
    .expect_err("404 desktop download must fail");
    stop.store(true, std::sync::atomic::Ordering::Release);
    let _ = std::net::TcpStream::connect(("127.0.0.1", port));
    server.join().expect("join 404 server");
    assert!(error.to_string().contains("404") || error.to_string().contains("supported on macOS"));
    assert!(
        !cli_marker.exists(),
        "standalone CLI must not be mutated before desktop package download succeeds"
    );
}

#[test]
fn sanitize_relaunch_desktop_command_strips_internal_upgrade_and_worker_env() {
    let mut command = Command::new("bifrost");
    command.env(bifrost_core::EXTERNAL_CLI_WORKER_ENV, "1");
    command.env(
        bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV,
        "tok",
    );
    command.env(
        bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV,
        "1",
    );
    command.env(DESKTOP_UPGRADE_HANDOFF_ENV, "1");
    command.env(crate::commands::upgrade::WEBVIEW_UPGRADE_ORIGIN_ENV, "1");
    command.env(PARENT_UPGRADE_LOCK_TOKEN_ENV, "lock-tok");
    command.env(PARENT_UPGRADE_LOCK_OWNER_PID_ENV, "123");
    command.env("BIFROST_DESKTOP_CORE", "1");
    command.env("BIFROST_DESKTOP_STARTUP_SESSION_ID", "sess-1");
    command.env("BIFROST_DETACHED_DAEMON_CHILD", "1");
    command.env("BIFROST_SYSTEM_PROXY_RECOVERY_GENERATION_INTERNAL", "gen-1");
    sanitize_relaunch_desktop_command(&mut command);

    for key in [
        bifrost_core::EXTERNAL_CLI_WORKER_ENV,
        bifrost_core::upgrade_progress::DETACHED_UPGRADE_EXEC_TOKEN_ENV,
        bifrost_core::upgrade_progress::DETACHED_DESKTOP_UPGRADE_ENV,
        DESKTOP_UPGRADE_HANDOFF_ENV,
        crate::commands::upgrade::WEBVIEW_UPGRADE_ORIGIN_ENV,
        PARENT_UPGRADE_LOCK_TOKEN_ENV,
        PARENT_UPGRADE_LOCK_OWNER_PID_ENV,
        "BIFROST_DESKTOP_CORE",
        "BIFROST_DESKTOP_STARTUP_SESSION_ID",
        "BIFROST_DETACHED_DAEMON_CHILD",
        "BIFROST_SYSTEM_PROXY_RECOVERY_GENERATION_INTERNAL",
    ] {
        assert!(
            command
                .get_envs()
                .any(|(k, v)| k == std::ffi::OsStr::new(key) && v.is_none()),
            "{key} must be stripped from relaunched desktop environment"
        );
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    restart_desktop_app(Path::new("/tmp/Bifrost")).expect("noop on unsupported desktop OS");
}

#[cfg(target_os = "macos")]
#[test]
fn restart_desktop_app_reports_macos_open_failure() {
    let temp = tempfile::tempdir().expect("tempdir");
    let missing_app = temp.path().join("DefinitelyMissingBifrost.app");
    let error = restart_desktop_app(&missing_app)
        .expect_err("open against a non-existent bundle must surface an error");
    assert!(error.to_string().contains("failed to relaunch desktop app"));
}

#[cfg(target_os = "macos")]
#[test]
fn app_upgrade_converges_stale_cli_when_desktop_is_already_at_target() {
    use std::os::unix::fs::PermissionsExt;

    const CHILD_ENV: &str = "BIFROST_TEST_APP_ALREADY_TARGET_CLI_CONVERGE_CHILD";
    const TEST_NAME: &str = "commands::app::tests::install_failures::app_upgrade_converges_stale_cli_when_desktop_is_already_at_target";
    if env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = Command::new(env::current_exe().expect("test exe"))
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env_remove(bifrost_core::EXTERNAL_CLI_WORKER_ENV)
            .status()
            .expect("spawn isolated cli convergence test");
        assert!(status.success(), "isolated cli convergence test failed");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("data");
    let app_dir = temp.path().join("apps");
    let cli_dir = temp.path().join("bin");
    fs::create_dir_all(&data_dir).expect("data dir");
    fs::create_dir_all(app_dir.join("Bifrost.app/Contents")).expect("app contents");
    fs::create_dir_all(&cli_dir).expect("cli dir");
    fs::write(
        app_dir.join("Bifrost.app/Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>99.0.1</string></dict></plist>"#,
    )
    .expect("write target plist");

    let cli_ran = temp.path().join("cli-converged");
    let fake_cli = cli_dir.join("bifrost");
    fs::write(
        &fake_cli,
        format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'bifrost 99.0.1'; exit 0; fi\ntouch '{}'\nexit 0\n",
            cli_ran.display()
        ),
    )
    .expect("write fake cli");
    fs::set_permissions(&fake_cli, fs::Permissions::from_mode(0o755)).expect("chmod cli");

    env::set_var("BIFROST_DATA_DIR", &data_dir);
    env::set_var("BIFROST_INSTALL_DIR", &cli_dir);
    install_or_upgrade_app(AppInstallRequest {
        operation: AppOperation::Upgrade,
        package: None,
        app_dir: Some(app_dir.clone()),
        version: Some("99.0.1".to_string()),
        include_cli: true,
        source: Some("desktop".to_string()),
        dry_run: true,
        yes: true,
    })
    .expect("dry-run succeeds without mutating");
    install_or_upgrade_app(AppInstallRequest {
        operation: AppOperation::Upgrade,
        package: None,
        app_dir: Some(app_dir.clone()),
        version: Some("99.0.1".to_string()),
        include_cli: true,
        source: Some("desktop".to_string()),
        dry_run: false,
        yes: true,
    })
    .expect("already-current desktop still upgrades stale CLI");
    assert!(cli_ran.exists(), "stale CLI must be converged to target");
    let progress = bifrost_core::upgrade_progress::read_progress(&data_dir);
    assert_eq!(progress.phase, UpgradePhase::Completed);
    assert_eq!(progress.target_version.as_deref(), Some("99.0.1"));

    // Verify failed CLI convergence when Desktop is already at target records Failed progress.
    fs::write(&fake_cli, "#!/bin/sh\nexit 1\n").expect("write failing cli");
    fs::set_permissions(&fake_cli, fs::Permissions::from_mode(0o755)).expect("chmod failing cli");
    let err = install_or_upgrade_app(AppInstallRequest {
        operation: AppOperation::Upgrade,
        package: None,
        app_dir: Some(app_dir),
        version: Some("99.0.1".to_string()),
        include_cli: true,
        source: Some("desktop".to_string()),
        dry_run: false,
        yes: true,
    })
    .expect_err("failing CLI convergence must fail upgrade");
    assert!(err.to_string().contains("installed CLI upgrade exited"));
    let failed_progress = bifrost_core::upgrade_progress::read_progress(&data_dir);
    assert_eq!(failed_progress.phase, UpgradePhase::Failed);
}

#[cfg(target_os = "macos")]
#[test]
fn rollback_deferred_cli_restart_restores_cli_when_desktop_is_not_at_target() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let app_path = temp.path().join("Bifrost.app");
    fs::create_dir_all(app_path.join("Contents")).expect("app contents");
    fs::write(
        app_path.join("Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.0.217</string></dict></plist>"#,
    )
    .expect("write old plist");

    let target = temp.path().join("bifrost");
    let backup = target.with_extension("backup");
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.217'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.218'\n").expect("write new cli");
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).expect("chmod backup");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");

    let guard = DeferredCliRollbackGuard {
        deferred: Some(DeferredAppManagedCliRestart::new_for_test(
            target.clone(),
            true,
            true,
        )),
        install_path: &app_path,
        target_version: "0.0.218",
    };
    drop(guard);
    assert!(
        fs::read_to_string(&target).unwrap().contains("0.0.217"),
        "failed .app install must roll back CLI binary to avoid split CLI/Desktop state"
    );
    assert!(!backup.exists());

    // Disarming the guard via take() commits without rolling back.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.217'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.218'\n").expect("write new cli");
    let guard = DeferredCliRollbackGuard {
        deferred: Some(DeferredAppManagedCliRestart::new_for_test(
            target.clone(),
            true,
            false,
        )),
        install_path: &app_path,
        target_version: "0.0.218",
    };
    let taken = guard.take().expect("taken deferred restart");
    taken
        .commit_and_restart_proxy()
        .expect("commit without proxy restart succeeds");
    assert!(fs::read_to_string(&target).unwrap().contains("0.0.218"));
    assert!(!backup.exists());

    // Exercise upgrade_cli_before_desktop_install for direct CLI source on current version.
    let cli_deferred = upgrade_cli_before_desktop_install("cli", env!("CARGO_PKG_VERSION"))
        .expect("direct CLI deferred upgrade on current version");
    if let Some(deferred) = cli_deferred {
        assert!(!deferred.has_backup_for_test());
    }
}

#[test]
fn bundle_preflight_and_failed_shutdown_preserve_progress_and_old_bundle() {
    const CHILD_ENV: &str = "BIFROST_TEST_APP_PARTIAL_STOP_RECOVERY_CHILD";
    const TEST_NAME: &str = "commands::app::tests::install_failures::bundle_preflight_and_failed_shutdown_preserve_progress_and_old_bundle";
    if env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = Command::new(env::current_exe().expect("test exe"))
            .args(["--exact", TEST_NAME])
            .env(CHILD_ENV, "1")
            .status()
            .expect("isolated recovery fixture");
        assert!(status.success());
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("data");
    env::set_var("BIFROST_DATA_DIR", &dir);
    fs::create_dir_all(&dir).unwrap();
    let bundle = temp.path().join(MACOS_APP_BUNDLE);
    fs::create_dir(&bundle).unwrap();
    fs::write(bundle.join("old"), "old app").unwrap();

    let refused = record_failed_app_progress(
        Err::<(), _>(BifrostError::Config(
            "unverified bundle process PID 12".into(),
        )),
        "99.0.1",
        "cli",
    )
    .unwrap_err();
    assert!(refused.to_string().contains("PID 12"));
    let progress = bifrost_core::upgrade_progress::read_progress(&dir);
    assert_eq!(progress.phase, UpgradePhase::Failed);
    assert!(progress.error.unwrap().contains("PID 12"));
    record_failed_app_progress(Ok(()), "99.0.1", "cli").unwrap();

    let marker = dir.join("desktop-upgrade-relaunch.json");
    let payload = "{\"old\": true}";
    fs::write(&marker, payload).unwrap();
    let previous = crate::process::RuntimeInfo::new(
        123,
        19876,
        None,
        None,
        crate::process::RuntimeStartMode::Desktop,
    );
    let recovery = AppInstallRecovery {
        data_dir: &dir,
        install_path: &bundle,
        target_version: "99.0.1",
        progress_source: "cli",
        previous_runtime: Some(&previous),
        owned_marker: Some(payload),
    };
    assert!(recovery
        .finish_shutdown(Ok(true), |_, _, _| panic!("unexpected recovery"))
        .unwrap());
    let error = recovery
        .finish_shutdown(
            Err(BifrostError::Config("shutdown timeout".into())),
            |path, error, snapshot| {
                assert_eq!(path, bundle);
                assert_eq!(snapshot.unwrap().port, 19876);
                assert!(error.to_string().contains("shutdown timeout"));
                BifrostError::Config(format!("{error}; prior runtime unavailable"))
            },
        )
        .unwrap_err();
    assert!(error.to_string().contains("prior runtime unavailable"));
    assert!(
        !marker.exists(),
        "only this transaction's marker is removed"
    );
    let progress = bifrost_core::upgrade_progress::read_progress(&dir);
    assert_eq!(progress.phase, UpgradePhase::Failed);
    assert!(progress
        .error
        .unwrap()
        .contains("prior runtime unavailable"));

    // A newer marker must never be removed by an older recovery transaction.
    fs::write(&marker, "new transaction").unwrap();
    recovery
        .finish_shutdown(
            Err(BifrostError::Config("another failure".into())),
            |_, error, _| error,
        )
        .unwrap_err();
    assert_eq!(fs::read_to_string(&marker).unwrap(), "new transaction");

    let stage = temp.path().join("staging");
    fs::create_dir(&stage).unwrap();
    reject_staged_bundle_if_occupied(&stage, Ok(())).unwrap();
    assert!(stage.exists());
    let error = reject_staged_bundle_if_occupied(
        &stage,
        Err(BifrostError::Config("late external MCP PID 14".into())),
    )
    .unwrap_err();
    assert!(error.to_string().contains("PID 14"));
    assert!(!stage.exists());
    assert_eq!(fs::read_to_string(bundle.join("old")).unwrap(), "old app");

    // The production adapter is a no-op on platforms with no desktop shell;
    // use fakes below for desktop behavior so tests cannot relaunch a host app.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        recovery.relaunch_and_verify(&bundle).unwrap();
        let unsupported = crate::commands::upgrade::recover_desktop_after_failed_shutdown(
            &bundle,
            BifrostError::Config("platform has no desktop".into()),
            Some(&previous),
        );
        assert!(unsupported.to_string().contains("platform has no desktop"));
    }
}

#[test]
fn relaunch_verifies_existing_or_restarted_core_without_duplicate_shell() {
    let path = Path::new("isolated/Bifrost.app");
    let previous = crate::process::RuntimeInfo::new(
        123,
        19876,
        None,
        None,
        crate::process::RuntimeStartMode::Desktop,
    );
    let launches = std::cell::Cell::new(0);
    let verified = std::cell::Cell::new(0);
    let result = relaunch_and_verify_desktop(
        path,
        Some(&previous),
        |_| true,
        |_| panic!("existing shell must not restart"),
        |snapshot| {
            assert_eq!(snapshot.unwrap().port, 19876);
            verified.set(verified.get() + 1);
            Err(BifrostError::Config("core unavailable".into()))
        },
    );
    assert!(result.unwrap_err().to_string().contains("core unavailable"));
    relaunch_and_verify_desktop(
        path,
        Some(&previous),
        |_| false,
        |actual| {
            assert_eq!(actual, path);
            launches.set(launches.get() + 1);
            Ok(())
        },
        |snapshot| {
            assert_eq!(snapshot.unwrap().pid, 123);
            verified.set(verified.get() + 1);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(launches.get(), 1);
    assert_eq!(verified.get(), 2);
    let result = relaunch_and_verify_desktop(
        path,
        Some(&previous),
        |_| false,
        |_| Err(BifrostError::Config("relaunch failed".into())),
        |_| panic!("do not report recovery after failed launch"),
    );
    assert!(result.unwrap_err().to_string().contains("relaunch failed"));
}

#[test]
fn install_failure_cleans_marker_then_recovers_before_writing_failed_progress() {
    const CHILD_ENV: &str = "BIFROST_TEST_APP_INSTALL_FAILURE_PROGRESS_ORDER_CHILD";
    const TEST_NAME: &str = "commands::app::tests::install_failures::install_failure_cleans_marker_then_recovers_before_writing_failed_progress";
    if env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = Command::new(env::current_exe().expect("test exe"))
            .args(["--exact", TEST_NAME])
            .env(CHILD_ENV, "1")
            .status()
            .expect("spawn isolated install failure progress ordering test");
        assert!(status.success());
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("data");
    fs::create_dir_all(&dir).expect("create data dir");
    env::set_var("BIFROST_DATA_DIR", &dir);
    let bundle = temp.path().join(MACOS_APP_BUNDLE);
    fs::create_dir(&bundle).expect("create bundle");

    let marker = dir.join("desktop-upgrade-relaunch.json");
    let payload = "{\"transaction\": 1}";
    fs::write(&marker, payload).expect("write marker");
    let previous = crate::process::RuntimeInfo::new(
        123,
        19876,
        None,
        None,
        crate::process::RuntimeStartMode::Desktop,
    );
    let recovery = AppInstallRecovery {
        data_dir: &dir,
        install_path: &bundle,
        target_version: "99.0.1",
        progress_source: "cli",
        previous_runtime: Some(&previous),
        owned_marker: Some(payload),
    };

    write_app_progress(
        UpgradePhase::Installing,
        "Installing desktop app…",
        Some("99.0.1".to_string()),
        "cli",
        None,
        None,
    );

    // Successful install keeps the marker and does not write Failed progress.
    recovery
        .finish_install(true, Ok(()), |_| {
            panic!("successful install must not invoke recovery")
        })
        .expect("successful install");
    assert!(marker.exists());
    assert_eq!(
        bifrost_core::upgrade_progress::read_progress(&dir).phase,
        UpgradePhase::Installing
    );

    // Failed install cleans our marker first, runs recovery while progress is
    // still Installing, and persists the full error (including recovery failure
    // details) only after recovery finishes.
    let events = std::cell::RefCell::new(Vec::new());
    let error = recovery
        .finish_install(
            true,
            Err(BifrostError::Config("late bundle occupant PID 77".into())),
            |path| {
                assert_eq!(path, bundle);
                assert!(
                    !marker.exists(),
                    "relaunch marker must be removed before relaunching the old shell"
                );
                assert_eq!(
                    bifrost_core::upgrade_progress::read_progress(&dir).phase,
                    UpgradePhase::Installing,
                    "Failed progress must not be written before recovery finishes"
                );
                events.borrow_mut().push("recovery_ran");
                relaunch_and_verify_desktop(
                    path,
                    Some(&previous),
                    |_| false,
                    |_| Ok(()),
                    |_| {
                        Err(BifrostError::Config(
                            "original port 19876 unreachable".into(),
                        ))
                    },
                )
            },
        )
        .expect_err("install failure must propagate");
    assert_eq!(*events.borrow(), ["recovery_ran"]);
    let err_text = error.to_string();
    assert!(
        err_text.contains("late bundle occupant PID 77"),
        "{err_text}"
    );
    assert!(
        err_text.contains("prior desktop runtime recovery not verified"),
        "{err_text}"
    );
    assert!(
        err_text.contains("original port 19876 unreachable"),
        "{err_text}"
    );

    let progress = bifrost_core::upgrade_progress::read_progress(&dir);
    assert_eq!(progress.phase, UpgradePhase::Failed);
    let progress_error = progress.error.expect("failed progress must carry error");
    assert!(
        progress_error.contains("late bundle occupant PID 77"),
        "{progress_error}"
    );
    assert!(
        progress_error.contains("prior desktop runtime recovery not verified"),
        "{progress_error}"
    );
    assert!(
        progress_error.contains("original port 19876 unreachable"),
        "{progress_error}"
    );

    // When Desktop was not shut down, recovery is skipped, foreign markers are
    // preserved, and Failed progress still records the install error.
    fs::write(&marker, "{\"transaction\": 2}").expect("write newer marker");
    write_app_progress(
        UpgradePhase::Installing,
        "Installing desktop app…",
        Some("99.0.1".to_string()),
        "cli",
        None,
        None,
    );
    let no_shutdown_err = recovery
        .finish_install(
            false,
            Err(BifrostError::Config("corrupt dmg".into())),
            |_| panic!("must not relaunch when desktop was not shut down"),
        )
        .expect_err("install failure without shutdown must propagate");
    assert!(no_shutdown_err.to_string().contains("corrupt dmg"));
    assert_eq!(fs::read_to_string(&marker).unwrap(), "{\"transaction\": 2}");
    let progress = bifrost_core::upgrade_progress::read_progress(&dir);
    assert_eq!(progress.phase, UpgradePhase::Failed);
    assert!(progress.error.unwrap().contains("corrupt dmg"));
}
