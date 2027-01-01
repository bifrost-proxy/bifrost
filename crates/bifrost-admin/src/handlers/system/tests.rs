use super::{
    build_cli_install_status, check_unified_version_for_channel, check_version,
    current_core_is_desktop_owned, desktop_core_env_enabled,
    desktop_version_check_uses_standalone_cli, effective_upgrade_channel, get_overview,
    install_binary_atomically, install_cli_from_current_exe, merge_companion_update,
    normalize_progress, parse_upgrade_channel, read_matching_runtime_start_mode,
    resolve_core_desktop_ownership, resolve_detached_upgrade_program, spawn_upgrade_process,
    start_upgrade, upgrade_process_args, upgrade_process_environment, upgrade_request_plan,
    upgrade_start_lock, validate_upgrade_request_channel, validated_desktop_upgrade_origin,
    validated_webview_upgrade_origin, CliInstallRequest, StatusCode, UpgradeChannel,
};
use bifrost_core::upgrade_progress::{
    consume_detached_upgrade_exec_token, issue_desktop_upgrade_origin_token,
    issue_detached_desktop_upgrade_origin_token, DesktopUpgradeOriginKind, UpgradePhase,
    UpgradeProgress, DEFAULT_STALE_SECS, DETACHED_DESKTOP_UPGRADE_ENV,
    DETACHED_UPGRADE_EXEC_TOKEN_ENV,
};
use chrono::Utc;
use std::path::Path;
use std::sync::Arc;

fn version_response(current: &str, latest: &str, has_update: bool) -> crate::VersionCheckResponse {
    crate::VersionCheckResponse {
        has_update,
        current_version: current.to_string(),
        latest_version: Some(latest.to_string()),
        release_highlights: vec![format!("release {latest}")],
        release_url: Some(format!("https://example.test/v{latest}")),
        checked_at: Some("2026-07-18T00:00:00Z".to_string()),
    }
}

#[test]
fn companion_version_drift_keeps_the_unified_update_available() {
    let primary = version_response("0.0.156", "0.0.156", false);
    let companion = version_response("0.0.155", "0.0.156", true);
    let merged = merge_companion_update(primary, companion);
    assert!(merged.has_update);
    assert_eq!(merged.current_version, "0.0.155");
    assert_eq!(merged.latest_version.as_deref(), Some("0.0.156"));

    let primary_update = version_response("0.0.154", "0.0.156", true);
    let companion_update = version_response("0.0.155", "0.0.157", true);
    assert_eq!(
        merge_companion_update(primary_update, companion_update)
            .latest_version
            .as_deref(),
        Some("0.0.156"),
        "the primary target remains pinned when both components need an update"
    );
}

#[test]
fn desktop_version_check_only_probes_standalone_cli_for_desktop_owned_core() {
    assert!(desktop_version_check_uses_standalone_cli(true));
    assert!(!desktop_version_check_uses_standalone_cli(false));
}

#[cfg(unix)]
#[tokio::test]
async fn desktop_unified_version_check_executes_both_runtime_owner_paths() {
    const CHILD_ENV: &str = "BIFROST_TEST_DESKTOP_VERSION_OWNER_CHILD";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = std::process::Command::new(
            std::env::current_exe().expect("current test executable"),
        )
        .args([
            "--exact",
            "handlers::system::tests::desktop_unified_version_check_executes_both_runtime_owner_paths",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env_remove("BIFROST_DATA_DIR")
        .env_remove("BIFROST_APP_INSTALL_DIR")
        .env_remove("BIFROST_INSTALL_DIR")
        .env_remove(super::DESKTOP_CORE_ENV)
        .env_remove(super::DETACHED_DAEMON_CHILD_ENV)
        .status()
        .expect("spawn isolated desktop version owner test");
        assert!(
            status.success(),
            "isolated desktop version owner test failed"
        );
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    let cli_dir = dir.path().join("bin");
    std::fs::create_dir_all(&cli_dir).expect("create CLI dir");
    let cli_path = cli_dir.join("bifrost");
    std::fs::write(&cli_path, "#!/bin/sh\nprintf 'bifrost 0.0.1\\n'\n")
        .expect("write stale CLI fixture");
    let mut permissions = std::fs::metadata(&cli_path)
        .expect("stale CLI metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&cli_path, permissions).expect("make stale CLI executable");
    let _data_dir_guard = crate::test_env::BifrostDataDirGuard::set(dir.path());
    std::env::set_var("BIFROST_APP_INSTALL_DIR", dir.path().join("missing-app"));
    std::env::set_var("PATH", &cli_dir);
    std::fs::write(
        dir.path().join("version_cache.json"),
        serde_json::json!({
            "latest_version": env!("CARGO_PKG_VERSION"),
            "release_highlights": ["runtime owner test"],
            "checked_at": Utc::now(),
        })
        .to_string(),
    )
    .expect("write fresh version cache");
    let state = Arc::new(crate::state::AdminState::new(0));
    std::env::remove_var(super::DESKTOP_CORE_ENV);
    let cli_owned =
        check_unified_version_for_channel(state.clone(), false, UpgradeChannel::Desktop).await;
    assert!(!cli_owned.has_update);
    assert_eq!(cli_owned.current_version, env!("CARGO_PKG_VERSION"));
    std::env::set_var(super::DESKTOP_CORE_ENV, "1");
    let app_owned =
        check_unified_version_for_channel(state.clone(), false, UpgradeChannel::Desktop).await;
    assert!(app_owned.has_update);
    assert_eq!(app_owned.current_version, "0.0.1");
    assert_eq!(
        app_owned.latest_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    std::fs::write(&cli_path, "#!/bin/sh\nexit 1\n").expect("break CLI version fixture");
    let app_owned_without_cli_version =
        check_unified_version_for_channel(state, false, UpgradeChannel::Desktop).await;
    assert!(!app_owned_without_cli_version.has_update);
    assert_eq!(
        app_owned_without_cli_version.current_version,
        env!("CARGO_PKG_VERSION")
    );
}

#[test]
fn stale_active_progress_is_normalized_to_failed() {
    let mut progress = UpgradeProgress::new(UpgradePhase::Downloading, "Downloading…")
        .with_target(Some("0.0.104".to_string()))
        .with_source(Some("admin".to_string()));
    progress.updated_at =
        (Utc::now() - chrono::Duration::seconds(DEFAULT_STALE_SECS + 30)).to_rfc3339();

    let normalized = normalize_progress(progress);
    assert_eq!(normalized.phase, UpgradePhase::Failed);
    assert_eq!(normalized.target_version, Some("0.0.104".to_string()));
    assert_eq!(normalized.source, Some("admin".to_string()));
    assert!(normalized.error.is_some());
}

#[test]
fn fresh_active_progress_passes_through() {
    let progress =
        UpgradeProgress::new(UpgradePhase::Downloading, "Downloading…").with_percent(Some(42.0));
    let normalized = normalize_progress(progress.clone());
    assert_eq!(normalized.phase, UpgradePhase::Downloading);
    assert_eq!(normalized.percent, Some(42.0));
}

#[test]
fn terminal_progress_passes_through_even_when_old() {
    let mut completed = UpgradeProgress::new(UpgradePhase::Completed, "Done");
    completed.updated_at =
        (Utc::now() - chrono::Duration::seconds(DEFAULT_STALE_SECS + 300)).to_rfc3339();
    assert_eq!(normalize_progress(completed).phase, UpgradePhase::Completed);

    let idle = UpgradeProgress::idle();
    assert_eq!(normalize_progress(idle).phase, UpgradePhase::Idle);
}

#[test]
fn parse_upgrade_channel_defaults_to_cli_and_accepts_desktop_aliases() {
    assert_eq!(parse_upgrade_channel(None), UpgradeChannel::Cli);
    assert_eq!(
        parse_upgrade_channel(Some("refresh=true")),
        UpgradeChannel::Cli
    );
    assert_eq!(
        parse_upgrade_channel(Some("channel=desktop")),
        UpgradeChannel::Desktop
    );
    assert_eq!(
        parse_upgrade_channel(Some("refresh=true&target=desktop")),
        UpgradeChannel::Desktop
    );
    assert_eq!(
        parse_upgrade_channel(Some("source=desktop")),
        UpgradeChannel::Desktop
    );
}

#[test]
fn runtime_owner_overrides_the_request_channel() {
    assert_eq!(
        effective_upgrade_channel(UpgradeChannel::Desktop, false),
        UpgradeChannel::Cli
    );
    assert_eq!(
        effective_upgrade_channel(UpgradeChannel::Cli, true),
        UpgradeChannel::Desktop
    );
    assert!(desktop_core_env_enabled(Some("true".into())));
    assert!(desktop_core_env_enabled(Some("1".into())));
    assert!(!desktop_core_env_enabled(Some("0".into())));
    assert!(!desktop_core_env_enabled(None));

    assert_eq!(
        upgrade_request_plan(Some("channel=desktop"), false, 12345, 19900),
        (
            UpgradeChannel::Desktop,
            UpgradeChannel::Cli,
            Some((12345, 19900))
        )
    );
    assert_eq!(
        upgrade_request_plan(Some("channel=cli"), true, 12345, 19900),
        (UpgradeChannel::Cli, UpgradeChannel::Desktop, None)
    );
    assert_eq!(
        validate_upgrade_request_channel(UpgradeChannel::Cli, UpgradeChannel::Desktop, None),
        Err("A desktop-owned core must be upgraded from the Bifrost desktop app")
    );
    assert_eq!(
        validate_upgrade_request_channel(UpgradeChannel::Desktop, UpgradeChannel::Desktop, None),
        Err("A desktop-owned core must be upgraded from the Bifrost desktop app")
    );
    assert!(validate_upgrade_request_channel(
        UpgradeChannel::Desktop,
        UpgradeChannel::Desktop,
        Some(DesktopUpgradeOriginKind::Webview),
    )
    .is_ok());
    assert!(validate_upgrade_request_channel(
        UpgradeChannel::Desktop,
        UpgradeChannel::Desktop,
        Some(DesktopUpgradeOriginKind::DetachedCli),
    )
    .is_ok());
    assert!(
        validate_upgrade_request_channel(UpgradeChannel::Cli, UpgradeChannel::Cli, None).is_ok()
    );
    assert!(
        validate_upgrade_request_channel(UpgradeChannel::Desktop, UpgradeChannel::Cli, None)
            .is_ok()
    );

    let dir = tempfile::tempdir().expect("tempdir");
    assert!(!validated_webview_upgrade_origin(
        dir.path(),
        UpgradeChannel::Desktop,
        None,
    ));
    let token = issue_desktop_upgrade_origin_token(dir.path()).expect("issue desktop origin");
    assert!(!validated_webview_upgrade_origin(
        dir.path(),
        UpgradeChannel::Cli,
        Some(&token),
    ));
    assert!(validated_webview_upgrade_origin(
        dir.path(),
        UpgradeChannel::Desktop,
        Some(&token),
    ));
    assert!(!validated_webview_upgrade_origin(
        dir.path(),
        UpgradeChannel::Desktop,
        Some(&token),
    ));

    let detached =
        issue_detached_desktop_upgrade_origin_token(dir.path()).expect("issue detached origin");
    assert_eq!(
        validated_desktop_upgrade_origin(dir.path(), UpgradeChannel::Desktop, Some(&detached)),
        Some(DesktopUpgradeOriginKind::DetachedCli)
    );
    assert_eq!(
        validated_desktop_upgrade_origin(dir.path(), UpgradeChannel::Desktop, Some(&detached)),
        None
    );
}

#[tokio::test]
async fn upgrade_start_lock_serializes_claims() {
    let first = upgrade_start_lock().lock().await;
    assert!(upgrade_start_lock().try_lock().is_err());
    drop(first);
    assert!(upgrade_start_lock().try_lock().is_ok());
}

#[tokio::test]
async fn admin_upgrade_claims_once_and_pins_the_cached_target() {
    const CHILD_ENV: &str = "BIFROST_TEST_ADMIN_UPGRADE_HANDLER_CHILD";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args([
                    "--exact",
                    "handlers::system::tests::admin_upgrade_claims_once_and_pins_the_cached_target",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .env_remove(super::DESKTOP_CORE_ENV)
                .env_remove(super::DETACHED_DAEMON_CHILD_ENV)
                .status()
                .expect("spawn isolated Admin handler test");
        assert!(status.success(), "isolated Admin handler test failed");
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    std::env::set_var("BIFROST_DATA_DIR", dir.path());
    std::fs::write(
        dir.path().join("version_cache.json"),
        serde_json::json!({
            "latest_version": "999.0.0",
            "release_highlights": ["test release"],
            "checked_at": Utc::now(),
        })
        .to_string(),
    )
    .expect("write fresh version cache");
    let state = Arc::new(
        crate::state::AdminState::new(19990).with_version_checker(Arc::new(
            crate::version_check::VersionChecker::with_fetcher(|_| async {
                Some(("999.0.0".to_string(), vec!["test release".to_string()]))
            }),
        )),
    );

    let version = check_version(state.clone(), Some("channel=desktop")).await;
    assert_eq!(version.status(), StatusCode::OK);

    let token = issue_desktop_upgrade_origin_token(dir.path()).expect("issue desktop origin");
    let accepted =
        start_upgrade(state.clone(), Some("channel=desktop"), Some(token.as_str())).await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let progress = bifrost_core::upgrade_progress::read_progress(dir.path());
    assert_eq!(progress.target_version.as_deref(), Some("999.0.0"));
    assert_eq!(progress.source.as_deref(), Some("admin"));

    let conflict = start_upgrade(state, Some("channel=cli"), None).await;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
}

#[test]
fn upgrade_process_args_separate_cli_and_desktop_channels() {
    assert_eq!(
        upgrade_process_args(
            UpgradeChannel::Cli,
            Some("0.0.139"),
            Some((12345, 19900)),
            None,
        ),
        vec![
            "self-update",
            "--target",
            "0.0.139",
            "--source",
            "admin",
            "--running-proxy-pid",
            "12345",
            "--running-proxy-port",
            "19900",
        ]
    );
    assert_eq!(
        upgrade_process_args(
            UpgradeChannel::Desktop,
            Some("0.0.139"),
            Some((12345, 19900)),
            Some(Path::new("/Users/test/Applications")),
        ),
        vec![
            "app",
            "upgrade",
            "--version",
            "0.0.139",
            "--source",
            "desktop",
            "--app-dir",
            "/Users/test/Applications",
            "-y"
        ]
    );
    assert_eq!(
        upgrade_process_args(UpgradeChannel::Desktop, Some("0.0.139"), None, None),
        vec![
            "app",
            "upgrade",
            "--version",
            "0.0.139",
            "--source",
            "desktop",
            "-y"
        ],
        "desktop-owned Admin dispatch must let the bundled core resolve its active App path"
    );
    assert_eq!(
        upgrade_process_environment(
            UpgradeChannel::Cli,
            Some(DesktopUpgradeOriginKind::Webview),
            None,
        ),
        vec![(super::WEBVIEW_UPGRADE_ORIGIN_ENV, "1".to_string())],
        "a desktop WebView can initiate the CLI-owned orchestrator"
    );
    assert!(upgrade_process_environment(UpgradeChannel::Cli, None, None).is_empty());
    assert_eq!(
        upgrade_process_environment(
            UpgradeChannel::Desktop,
            Some(DesktopUpgradeOriginKind::Webview),
            None,
        ),
        vec![
            (super::WEBVIEW_UPGRADE_ORIGIN_ENV, "1".to_string()),
            (super::DESKTOP_UPGRADE_HANDOFF_ENV, "1".to_string()),
        ]
    );
    assert_eq!(
        upgrade_process_environment(
            UpgradeChannel::Desktop,
            Some(DesktopUpgradeOriginKind::DetachedCli),
            Some("exec-token-123"),
        ),
        vec![
            (DETACHED_DESKTOP_UPGRADE_ENV, "1".to_string()),
            (DETACHED_UPGRADE_EXEC_TOKEN_ENV, "exec-token-123".to_string()),
        ],
        "detached CLI delegation must own shutdown/relaunch directly without waiting on WebView handoff"
    );
}

#[test]
fn detached_upgrade_stages_executable_outside_windows_and_macos_desktop_installs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let install_root = temp.path().join("Bifrost");
    let bundled_bin_dir = install_root.join("resources").join("bin");
    std::fs::create_dir_all(&bundled_bin_dir).expect("create bundled bin dir");
    std::fs::write(install_root.join("bifrost-desktop.exe"), b"desktop")
        .expect("write fake desktop exe");
    let bundled_cli = bundled_bin_dir.join("bifrost.exe");
    std::fs::write(&bundled_cli, b"cli-binary").expect("write fake bundled cli");

    let (non_desktop_os, app_dir) =
        resolve_detached_upgrade_program(&bundled_cli, false, false, true)
            .expect("linux returns original path");
    assert_eq!(non_desktop_os, bundled_cli);
    assert_eq!(app_dir, None);

    let (non_detached, app_dir) =
        resolve_detached_upgrade_program(&bundled_cli, true, false, false)
            .expect("webview handoff returns original path");
    assert_eq!(non_detached, bundled_cli);
    assert_eq!(app_dir, None);

    let (staged, win_app_dir) = resolve_detached_upgrade_program(&bundled_cli, true, false, true)
        .expect("windows detached desktop stages binary outside install dir");
    assert_ne!(staged, bundled_cli);
    assert!(!staged.starts_with(&install_root));
    assert_eq!(win_app_dir.as_deref(), Some(install_root.as_path()));
    assert_eq!(std::fs::read(&staged).expect("read staged"), b"cli-binary");
    let _ = std::fs::remove_file(&staged);

    let standalone = temp.path().join("standalone").join("bifrost.exe");
    std::fs::create_dir_all(standalone.parent().unwrap()).expect("create standalone dir");
    std::fs::write(&standalone, b"standalone").expect("write standalone");
    let (unchanged, app_dir) = resolve_detached_upgrade_program(&standalone, true, false, true)
        .expect("standalone cli outside desktop dir is used directly");
    assert_eq!(unchanged, standalone);
    assert_eq!(app_dir, None);

    // macOS: bundled sidecar inside `Bifrost.app` must also be staged outside
    // the bundle while preserving the bundle's parent directory as `--app-dir`.
    let custom_apps = temp.path().join("CustomApplications");
    let mac_bundled_bin = custom_apps
        .join("Bifrost.app")
        .join("Contents")
        .join("Resources")
        .join("resources")
        .join("bin")
        .join("bifrost");
    std::fs::create_dir_all(mac_bundled_bin.parent().unwrap()).expect("create mac bundle bin");
    std::fs::write(&mac_bundled_bin, b"#!/bin/sh\nexit 0\n").expect("write fake mac cli");

    let (mac_staged, mac_app_dir) =
        resolve_detached_upgrade_program(&mac_bundled_bin, false, true, true)
            .expect("macOS detached desktop stages binary outside .app bundle");
    assert_ne!(mac_staged, mac_bundled_bin);
    assert!(!mac_staged.starts_with(custom_apps.join("Bifrost.app")));
    assert_eq!(mac_app_dir.as_deref(), Some(custom_apps.as_path()));
    assert_eq!(
        std::fs::read(&mac_staged).expect("read staged mac"),
        b"#!/bin/sh\nexit 0\n"
    );
    #[cfg(unix)]
    {
        let status = std::process::Command::new(&mac_staged)
            .status()
            .expect("staged unix updater must be executable");
        assert!(status.success());
    }
    let _ = std::fs::remove_file(&mac_staged);

    let (mac_standalone, app_dir) =
        resolve_detached_upgrade_program(&standalone, false, true, true)
            .expect("standalone cli outside .app bundle is used directly");
    assert_eq!(mac_standalone, standalone);
    assert_eq!(app_dir, None);
}

#[test]
fn upgrade_process_spawn_runs_in_an_isolated_data_dir() {
    const CHILD_ENV: &str = "BIFROST_TEST_ADMIN_UPGRADE_SPAWN_CHILD";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args([
                    "--exact",
                    "handlers::system::tests::upgrade_process_spawn_runs_in_an_isolated_data_dir",
                    "--nocapture",
                ])
                .env(CHILD_ENV, "1")
                .status()
                .expect("spawn isolated Admin upgrade test");
        assert!(status.success(), "isolated Admin upgrade test failed");
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    std::env::set_var("BIFROST_DATA_DIR", dir.path());
    spawn_upgrade_process(
        dir.path(),
        UpgradeChannel::Desktop,
        None,
        None,
        None,
        Some(DesktopUpgradeOriginKind::Webview),
    )
    .expect("spawn detached desktop upgrade command");

    spawn_upgrade_process(
        dir.path(),
        UpgradeChannel::Desktop,
        Some("999.0.0"),
        None,
        None,
        Some(DesktopUpgradeOriginKind::DetachedCli),
    )
    .expect("spawn detached CLI-delegated desktop upgrade command");

    let exec_tokens: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read data dir")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".detached-upgrade-exec-")
        })
        .collect();
    assert_eq!(
        exec_tokens.len(),
        1,
        "detached CLI desktop spawn must issue a one-time exec token"
    );
    let file_name = exec_tokens[0].file_name();
    let token = file_name
        .to_string_lossy()
        .trim_start_matches(".detached-upgrade-exec-")
        .trim_end_matches(".json")
        .to_string();
    assert!(consume_detached_upgrade_exec_token(dir.path(), &token));
    std::thread::sleep(std::time::Duration::from_millis(100));
}

#[test]
fn cli_install_status_uses_override_dir_and_path_hint() {
    let dir =
        std::env::temp_dir().join(format!("bifrost-cli-install-status-{}", std::process::id()));
    let current_exe = std::env::current_exe().expect("current exe");
    let status =
        build_cli_install_status(Some(dir.clone()), Some(current_exe), true).expect("status");

    assert_eq!(status.install_dir, dir.display().to_string());
    assert_eq!(
        status.install_path,
        dir.join(super::cli_binary_name()).display().to_string()
    );
    assert!(status.path_hint.is_some());
    assert!(status.dry_run);
}

#[test]
fn cli_install_copies_current_exe_to_override_dir_without_skills() {
    let dir = std::env::temp_dir().join(format!(
        "bifrost-cli-install-copy-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let response = install_cli_from_current_exe(CliInstallRequest {
        install_dir: Some(dir.clone()),
        install_skills: Some(false),
        dry_run: Some(false),
    })
    .expect("install cli");

    let install_path = dir.join(super::cli_binary_name());
    assert!(install_path.exists());
    assert!(response.installed);
    assert_eq!(response.install_path, install_path.display().to_string());
    assert_eq!(response.skills_installed, None);
    assert_eq!(
        response.skills_message,
        Some("Bifrost AI skill installation skipped".to_string())
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cli_install_with_skill_failure_still_installs_cli_binary() {
    let dir = std::env::temp_dir().join(format!(
        "bifrost-cli-install-with-skills-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let response = install_cli_from_current_exe(CliInstallRequest {
        install_dir: Some(dir.clone()),
        install_skills: Some(true),
        dry_run: Some(false),
    })
    .expect("install cli");

    let install_path = dir.join(super::cli_binary_name());
    assert!(install_path.exists());
    assert!(response.installed);
    assert_eq!(response.install_path, install_path.display().to_string());
    assert_eq!(response.skills_installed, Some(false));
    assert!(response
        .skills_message
        .as_deref()
        .unwrap_or_default()
        .contains("install-skill"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn install_binary_atomically_skips_when_source_is_target() {
    let dir = std::env::temp_dir().join(format!(
        "bifrost-cli-install-same-file-{}-{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).expect("create dir");
    let path = dir.join(super::cli_binary_name());
    std::fs::write(&path, b"same-file").expect("write source");

    install_binary_atomically(&path, &path).expect("same file install");

    assert_eq!(
        std::fs::read(&path).expect("read source"),
        b"same-file".to_vec()
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn core_desktop_ownership_reconciles_runtime_json_and_detached_daemon_env() {
    assert!(resolve_core_desktop_ownership(true, false, Some("desktop")));
    assert!(resolve_core_desktop_ownership(true, false, None));
    assert!(resolve_core_desktop_ownership(true, false, Some("unknown")));
    assert!(!resolve_core_desktop_ownership(false, false, None));
    assert!(resolve_core_desktop_ownership(
        false,
        false,
        Some("desktop")
    ));

    // Detached daemon child or explicit daemon/foreground runtime.json must
    // override a leaked BIFROST_DESKTOP_CORE=1 so CLI delegation never hits 409.
    assert!(!resolve_core_desktop_ownership(true, true, None));
    assert!(!resolve_core_desktop_ownership(true, true, Some("daemon")));
    assert!(!resolve_core_desktop_ownership(true, true, Some("desktop")));
    assert!(!resolve_core_desktop_ownership(true, false, Some("daemon")));
    assert!(!resolve_core_desktop_ownership(
        true,
        false,
        Some("foreground")
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        read_matching_runtime_start_mode(dir.path(), 100, 9900, Some(10_000)),
        None
    );

    std::fs::write(dir.path().join("runtime.json"), "{invalid-json").expect("write invalid");
    assert_eq!(
        read_matching_runtime_start_mode(dir.path(), 100, 9900, Some(10_000)),
        None
    );

    std::fs::write(
        dir.path().join("runtime.json"),
        r#"{"pid":100,"port":9900,"started_at_ms":10000,"runtime_start_mode":"Daemon"}"#,
    )
    .expect("write runtime");
    assert_eq!(
        read_matching_runtime_start_mode(dir.path(), 100, 9900, Some(10_500)).as_deref(),
        Some("daemon")
    );
    assert_eq!(
        read_matching_runtime_start_mode(dir.path(), 101, 9900, Some(10_000)),
        None
    );
    assert_eq!(
        read_matching_runtime_start_mode(dir.path(), 100, 9901, Some(10_000)),
        None
    );
    assert_eq!(
        read_matching_runtime_start_mode(dir.path(), 100, 9900, Some(20_000)),
        None
    );

    // Legacy `start_mode` alias is also honored.
    std::fs::write(
        dir.path().join("runtime.json"),
        r#"{"pid":100,"port":9900,"start_mode":"desktop"}"#,
    )
    .expect("write legacy runtime");
    assert_eq!(
        read_matching_runtime_start_mode(dir.path(), 100, 9900, Some(10_000)).as_deref(),
        Some("desktop")
    );
}

#[tokio::test]
async fn admin_upgrade_avoids_409_deadlock_on_leaked_desktop_env_and_enforces_desktop_token() {
    use http_body_util::BodyExt;

    const CHILD_ENV: &str = "BIFROST_TEST_ADMIN_UPGRADE_OWNERSHIP_CONSISTENCY_CHILD";
    const TEST_NAME: &str = "handlers::system::tests::admin_upgrade_avoids_409_deadlock_on_leaked_desktop_env_and_enforces_desktop_token";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_ENV, "1")
                .env_remove(super::DESKTOP_CORE_ENV)
                .env_remove(super::DETACHED_DAEMON_CHILD_ENV)
                .status()
                .expect("spawn isolated ownership consistency test");
        assert!(
            status.success(),
            "isolated ownership consistency test failed"
        );
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    std::env::set_var("BIFROST_DATA_DIR", dir.path());
    std::env::set_var(super::DESKTOP_CORE_ENV, "1");
    std::env::remove_var(super::DETACHED_DAEMON_CHILD_ENV);
    std::fs::write(
        dir.path().join("version_cache.json"),
        serde_json::json!({
            "latest_version": "999.0.0",
            "release_highlights": ["ownership consistency test"],
            "checked_at": Utc::now(),
        })
        .to_string(),
    )
    .expect("write version cache");

    let pid = std::process::id();
    let port = 19991;
    let state = Arc::new(
        crate::state::AdminState::new(port).with_version_checker(Arc::new(
            crate::version_check::VersionChecker::with_fetcher(|_| async {
                Some((
                    "999.0.0".to_string(),
                    vec!["ownership consistency test".to_string()],
                ))
            }),
        )),
    );

    // 1. Daemon runtime with leaked BIFROST_DESKTOP_CORE=1 must be treated as CLI-owned.
    std::fs::write(
        dir.path().join("runtime.json"),
        serde_json::json!({
            "pid": pid,
            "port": port,
            "runtime_start_mode": "daemon",
        })
        .to_string(),
    )
    .expect("write daemon runtime");
    assert!(!current_core_is_desktop_owned(dir.path(), pid, port));

    let overview_resp = get_overview(state.clone()).await;
    let overview_bytes = overview_resp
        .into_body()
        .collect()
        .await
        .expect("collect overview")
        .to_bytes();
    let overview_json: serde_json::Value =
        serde_json::from_slice(&overview_bytes).expect("parse overview");
    assert_eq!(overview_json["server"]["desktop_owned"], false);

    let accepted = start_upgrade(state.clone(), Some("channel=cli"), None).await;
    assert_eq!(
        accepted.status(),
        StatusCode::ACCEPTED,
        "daemon runtime with leaked BIFROST_DESKTOP_CORE=1 must accept channel=cli without 409 deadlock"
    );
    let progress = bifrost_core::upgrade_progress::read_progress(dir.path());
    assert_eq!(progress.source.as_deref(), Some("admin"));

    // Reset progress before checking genuine Desktop-owned runtime.
    bifrost_core::upgrade_progress::write_progress(dir.path(), &UpgradeProgress::idle());

    // 2. Genuine Desktop-owned runtime must still strictly require channel=desktop + valid token.
    std::fs::write(
        dir.path().join("runtime.json"),
        serde_json::json!({
            "pid": pid,
            "port": port,
            "runtime_start_mode": "desktop",
        })
        .to_string(),
    )
    .expect("write desktop runtime");
    assert!(current_core_is_desktop_owned(dir.path(), pid, port));

    let desktop_overview = get_overview(state.clone()).await;
    let desktop_overview_bytes = desktop_overview
        .into_body()
        .collect()
        .await
        .expect("collect desktop overview")
        .to_bytes();
    let desktop_overview_json: serde_json::Value =
        serde_json::from_slice(&desktop_overview_bytes).expect("parse desktop overview");
    assert_eq!(desktop_overview_json["server"]["desktop_owned"], true);

    let rejected_cli = start_upgrade(state.clone(), Some("channel=cli"), None).await;
    assert_eq!(rejected_cli.status(), StatusCode::CONFLICT);
    let rejected_missing_token = start_upgrade(state.clone(), Some("channel=desktop"), None).await;
    assert_eq!(rejected_missing_token.status(), StatusCode::CONFLICT);

    let token =
        issue_detached_desktop_upgrade_origin_token(dir.path()).expect("issue detached token");
    let accepted_desktop =
        start_upgrade(state, Some("channel=desktop"), Some(token.as_str())).await;
    assert_eq!(accepted_desktop.status(), StatusCode::ACCEPTED);
    let progress = bifrost_core::upgrade_progress::read_progress(dir.path());
    assert_eq!(progress.source.as_deref(), Some("desktop"));
}

#[tokio::test]
async fn start_upgrade_bypasses_fresh_up_to_date_version_cache_while_check_version_keeps_cache() {
    use http_body_util::BodyExt;
    const CHILD_ENV: &str = "BIFROST_TEST_ADMIN_UPGRADE_FORCE_REFRESH_CHILD";
    const TEST_NAME: &str =
        "handlers::system::tests::start_upgrade_bypasses_fresh_up_to_date_version_cache_while_check_version_keeps_cache";
    if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_ENV, "1")
                .env_remove(super::DESKTOP_CORE_ENV)
                .env_remove(super::DETACHED_DAEMON_CHILD_ENV)
                .env_remove("BIFROST_APP_INSTALL_DIR")
                .status()
                .expect("spawn isolated force-refresh upgrade test");
        assert!(
            status.success(),
            "isolated force-refresh upgrade test failed"
        );
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    std::env::set_var("BIFROST_DATA_DIR", dir.path());
    std::env::set_var("BIFROST_APP_INSTALL_DIR", dir.path().join("missing-app"));
    // Seed a fresh version_cache.json claiming current version is already latest.
    std::fs::write(
        dir.path().join("version_cache.json"),
        serde_json::json!({
            "latest_version": env!("CARGO_PKG_VERSION"),
            "release_highlights": ["stale cached release"],
            "checked_at": Utc::now(),
        })
        .to_string(),
    )
    .expect("write fresh up-to-date version cache");

    let fetch_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fetch_count_cb = fetch_count.clone();
    let state = Arc::new(
        crate::state::AdminState::new(19992).with_version_checker(Arc::new(
            crate::version_check::VersionChecker::with_fetcher(move |_| {
                let counter = fetch_count_cb.clone();
                async move {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Some((
                        "999.0.1".to_string(),
                        vec!["fresh remote release".to_string()],
                    ))
                }
            }),
        )),
    );

    // Background / default check_version (refresh=false) still honors the fresh cache.
    let cached_resp = check_version(state.clone(), None).await;
    assert_eq!(cached_resp.status(), StatusCode::OK);
    let cached_bytes = cached_resp
        .into_body()
        .collect()
        .await
        .expect("collect cached check_version")
        .to_bytes();
    let cached_json: serde_json::Value =
        serde_json::from_slice(&cached_bytes).expect("parse cached check_version");
    assert_eq!(cached_json["has_update"], false);
    assert_eq!(fetch_count.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Explicit POST /api/system/upgrade must force_refresh=true and discover 999.0.1.
    let accepted = start_upgrade(state, Some("channel=cli"), None).await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    assert_eq!(fetch_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    let progress = bifrost_core::upgrade_progress::read_progress(dir.path());
    assert_eq!(progress.target_version.as_deref(), Some("999.0.1"));
}

#[tokio::test]
async fn memory_diagnostics_refreshes_the_current_process() {
    use http_body_util::BodyExt;
    let state = Arc::new(crate::state::AdminState::new(0));
    let response = super::get_memory_diagnostics(state).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let info: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let process = &info["process"];
    assert_eq!(process["pid"], std::process::id());
    assert!(process["cpu_usage_percent"].as_f64().unwrap().is_finite());
    assert!(process["rss_kib"].as_u64().unwrap() > 0);
    assert!(process["system_total_kib"].as_u64().unwrap() >= process["rss_kib"].as_u64().unwrap());
}
