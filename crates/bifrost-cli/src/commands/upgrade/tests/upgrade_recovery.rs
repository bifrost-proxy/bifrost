use super::*;

#[test]
fn desktop_child_progress_watch_accepts_only_fresh_matching_activity() {
    use bifrost_core::upgrade_progress::{write_progress, UpgradePhase, UpgradeProgress};

    let temp = tempfile::tempdir().expect("tempdir");
    let mut watch = ChildProgressWatch::new(temp.path(), "0.0.162", "desktop");
    assert!(
        !watch.observe_activity(),
        "missing progress is not activity"
    );
    fs::write(
        bifrost_core::upgrade_progress::progress_file_path(temp.path()),
        "{not-json",
    )
    .expect("write invalid progress");
    assert!(
        !watch.observe_activity(),
        "invalid progress is not child activity"
    );

    let mut matching = UpgradeProgress::new(UpgradePhase::Downloading, "42%")
        .with_target(Some("0.0.162".to_string()))
        .with_source(Some("desktop".to_string()));
    matching.updated_at = "2026-07-24T10:00:00Z".to_string();
    write_progress(temp.path(), &matching);
    assert!(watch.observe_activity());
    assert!(
        !watch.observe_activity(),
        "the same progress record cannot extend the stall deadline repeatedly"
    );

    let mut wrong_source = matching.clone();
    wrong_source.source = Some("admin".to_string());
    wrong_source.updated_at = "2026-07-24T10:00:01Z".to_string();
    write_progress(temp.path(), &wrong_source);
    assert!(!watch.observe_activity());

    matching.updated_at = "2026-07-24T10:00:02Z".to_string();
    write_progress(temp.path(), &matching);
    assert!(watch.observe_activity());

    let seeded = tempfile::tempdir().expect("seeded tempdir");
    write_progress(seeded.path(), &matching);
    let mut seeded_watch = ChildProgressWatch::new(seeded.path(), "0.0.162", "desktop");
    assert!(
        !seeded_watch.observe_activity(),
        "progress that predates the child cannot extend its stall deadline"
    );
    matching.updated_at = "2026-07-24T10:00:02.500Z".to_string();
    write_progress(seeded.path(), &matching);
    assert!(seeded_watch.observe_activity());

    matching.phase = UpgradePhase::Completed;
    matching.updated_at = "2026-07-24T10:00:03Z".to_string();
    write_progress(temp.path(), &matching);
    assert!(
        !watch.observe_activity(),
        "terminal progress is not activity"
    );
}

#[test]
#[cfg(unix)]
fn desktop_child_progress_extends_the_stall_deadline() {
    use bifrost_core::upgrade_progress::{write_progress, UpgradePhase, UpgradeProgress};

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(600));
        let mut progress = UpgradeProgress::new(UpgradePhase::Downloading, "still moving")
            .with_target(Some("0.0.162".to_string()))
            .with_source(Some("desktop".to_string()));
        progress.updated_at = "2026-07-24T10:00:04Z".to_string();
        write_progress(&data_dir, &progress);
    });
    let output = command_output_with_timeout_and_env_inner(
        Path::new("/bin/sleep"),
        &["1.2".to_string()],
        Duration::from_secs(1),
        Duration::from_millis(25),
        &[("PATH", "/nonexistent")],
        None,
        ChildActivityWatch::StructuredProgress(ChildProgressWatch::new(
            temp.path(),
            "0.0.162",
            "desktop",
        )),
    )
    .expect("child command result");
    writer.join().expect("progress writer");
    assert_eq!(output.status, TimedCommandStatus::Success, "{output:?}");
}

#[test]
#[cfg(unix)]
fn desktop_child_streaming_wrapper_selects_structured_progress_watch() {
    let temp = tempfile::tempdir().expect("tempdir");
    let output = command_output_with_timeout_and_env_streaming(
        Path::new("/bin/sh"),
        &["-c".to_string(), "true".to_string()],
        Duration::from_secs(1),
        Duration::from_millis(25),
        &[],
        None,
        Some(ChildProgressWatch::new(temp.path(), "0.0.162", "desktop")),
    )
    .expect("structured progress wrapper command");

    assert_eq!(output.status, TimedCommandStatus::Success);
}

#[test]
#[cfg(unix)]
fn desktop_child_streamed_output_extends_the_stall_deadline() {
    let output = command_output_with_timeout_and_env_inner(
        Path::new("/bin/sh"),
        &[
            "-c".to_string(),
            "sleep 0.6; printf moving; sleep 0.6".to_string(),
        ],
        Duration::from_secs(1),
        Duration::from_millis(25),
        &[],
        None,
        ChildActivityWatch::StreamedOutput,
    )
    .expect("child command result");

    assert_eq!(output.status, TimedCommandStatus::Success);
    assert_eq!(output.stdout, "moving");
}

#[test]
#[cfg(unix)]
fn desktop_child_structured_progress_ignores_chatty_stdout() {
    let temp = tempfile::tempdir().expect("tempdir");
    let output = command_output_with_timeout_and_env_inner(
        Path::new("/bin/sh"),
        &[
            "-c".to_string(),
            "while true; do printf moving; sleep 0.05; done".to_string(),
        ],
        Duration::from_millis(250),
        Duration::from_millis(25),
        &[],
        None,
        ChildActivityWatch::StructuredProgress(ChildProgressWatch::new(
            temp.path(),
            "0.0.162",
            "desktop",
        )),
    )
    .expect("child command result");

    assert_eq!(output.status, TimedCommandStatus::TimedOut);
    assert!(
        output.stdout.contains("moving"),
        "stdout is still forwarded for diagnostics"
    );
}

#[test]
fn installed_upgrade_attempts_proxy_restart_even_when_desktop_update_fails() {
    let restart_called = std::cell::Cell::new(false);
    let result = finish_installed_upgrade_steps(
        UpgradeBehavior::background(),
        || {
            Err(BifrostError::Config(
                "desktop package download timed out".to_string(),
            ))
        },
        || {
            restart_called.set(true);
            Ok(())
        },
    );

    assert!(restart_called.get());
    assert!(result
        .expect_err("desktop failure remains visible")
        .to_string()
        .contains("desktop package download timed out"));
}

#[test]
fn installed_upgrade_does_not_launch_desktop_after_proxy_restart_failure() {
    let desktop_called = std::cell::Cell::new(false);
    let error = finish_installed_upgrade_steps(
        UpgradeBehavior::background(),
        || {
            desktop_called.set(true);
            Ok(())
        },
        || Err(BifrostError::Config("restart failed".to_string())),
    )
    .expect_err("proxy restart fails");
    assert!(error.to_string().contains("restart failed"));
    assert!(
        !desktop_called.get(),
        "Desktop must not take over a failed CLI restart"
    );
}

#[test]
fn upgrade_restarts_cli_before_launching_desktop() {
    let events = std::cell::RefCell::new(Vec::new());
    finish_installed_upgrade_steps(
        UpgradeBehavior::background(),
        || {
            events.borrow_mut().push("desktop");
            Ok(())
        },
        || {
            events.borrow_mut().push("cli_ready");
            Ok(())
        },
    )
    .expect("upgrade completes");
    assert_eq!(*events.borrow(), ["cli_ready", "desktop"]);
}

#[test]
fn upgrade_freezes_desktop_ownership_before_companion_changes_runtime() {
    let runtime = RuntimeInfo::new(123, 19900, None, None, RuntimeStartMode::Desktop);
    let behavior = UpgradeBehavior::background().for_runtime_owner(Some(&runtime));
    let restart_called = std::cell::Cell::new(false);
    finish_installed_upgrade_steps(
        behavior,
        || Ok(()),
        || {
            restart_called.set(true);
            Ok(())
        },
    )
    .expect("Desktop owns its server restart");
    assert!(!restart_called.get());
    for mode in [RuntimeStartMode::Daemon, RuntimeStartMode::Foreground] {
        let runtime = RuntimeInfo::new(123, 19900, None, None, mode);
        assert!(
            UpgradeBehavior::background()
                .for_runtime_owner(Some(&runtime))
                .restart_proxy
        );
        assert!(
            !UpgradeBehavior::interactive(false, true)
                .for_runtime_owner(Some(&runtime))
                .restart_proxy
        );
    }
    assert!(
        UpgradeBehavior::background()
            .for_runtime_owner(None)
            .restart_proxy
    );
}

#[test]
fn installed_upgrade_skips_proxy_restart_when_behavior_disables_it() {
    let restart_called = std::cell::Cell::new(false);
    finish_installed_upgrade_steps(
        UpgradeBehavior::interactive(false, true),
        || Ok(()),
        || {
            restart_called.set(true);
            Ok(())
        },
    )
    .expect("desktop-only completion");
    assert!(!restart_called.get());
}

#[test]
fn download_status_messages_cover_primary_fallback_and_retry_sources() {
    assert_eq!(
        download_source_progress_message("https://github.com", 0),
        "Connecting to download source github.com…"
    );
    assert_eq!(
        download_source_progress_message("https://ghfast.top/https://github.com", 1),
        "Trying fallback download source ghfast.top…"
    );
    assert_eq!(
        download_retry_progress_message(2, 3),
        "Retrying current download source (2/3)…"
    );
}

#[test]
fn already_latest_upgrade_attempts_proxy_restart_when_desktop_update_fails() {
    let restart_called = std::cell::Cell::new(false);
    let result = finish_already_latest_upgrade_steps(
        UpgradeBehavior::background(),
        || {
            Err(BifrostError::Config(
                "desktop package download timed out".to_string(),
            ))
        },
        || {
            restart_called.set(true);
            Ok(())
        },
    );

    assert!(restart_called.get());
    assert!(result
        .expect_err("desktop failure remains visible")
        .to_string()
        .contains("desktop package download timed out"));
}

#[test]
fn already_latest_upgrade_interactive_preserves_no_restart_behavior() {
    let restart_called = std::cell::Cell::new(false);
    finish_already_latest_upgrade_steps(
        UpgradeBehavior::interactive(false, false),
        || Ok(()),
        || {
            restart_called.set(true);
            Ok(())
        },
    )
    .expect("interactive already-latest upgrade");

    assert!(!restart_called.get());
}

#[test]
fn caller_managed_relaunch_preserves_runtime_owner_and_custom_port() {
    for mode in [RuntimeStartMode::Desktop, RuntimeStartMode::Daemon] {
        let runtime = RuntimeInfo::new(456, 18888, None, None, mode);
        let marker =
            caller_managed_relaunch_marker(&runtime, 123, Path::new("/tmp/Bifrost.app"), "0.0.190");
        assert_eq!(marker["proxy_port"], 18888);
        assert_eq!(marker["old_app_pid"], 123);
        assert_eq!(marker["target_version"], "0.0.190");
        if mode == RuntimeStartMode::Desktop {
            assert_eq!(marker["old_core_pid"], 456);
            assert!(marker["observed_external_core_pid"].is_null());
        } else {
            assert!(marker["old_core_pid"].is_null());
            assert_eq!(marker["observed_external_core_pid"], 456);
        }
    }
}

#[test]
fn select_running_desktop_process_excludes_current_updater_pid_on_macos_and_windows() {
    let mac_app = PathBuf::from("/Applications/Bifrost.app");
    let mac_updater =
        PathBuf::from("/Applications/Bifrost.app/Contents/Resources/resources/bin/bifrost");
    let mac_shell = PathBuf::from("/Applications/Bifrost.app/Contents/MacOS/bifrost-desktop");
    assert_eq!(
        select_running_desktop_process(&mac_app, 700, false, vec![(700, mac_updater.clone())]),
        None,
        "detached updater running from inside Bifrost.app must never match itself"
    );
    assert_eq!(
        select_running_desktop_process(
            &mac_app,
            700,
            false,
            vec![(700, mac_updater), (701, mac_shell.clone())],
        ),
        Some((701, mac_shell))
    );

    let win_app = PathBuf::from(r"C:\Users\u\AppData\Local\Bifrost\bifrost-desktop.exe");
    assert_eq!(
        select_running_desktop_process(
            &win_app,
            800,
            true,
            vec![(
                800,
                PathBuf::from(r"c:\users\u\appdata\local\bifrost\bifrost-desktop.exe")
            )],
        ),
        None
    );
    assert_eq!(
        select_running_desktop_process(
            &win_app,
            800,
            true,
            vec![(
                801,
                PathBuf::from(r"c:\users\u\appdata\local\bifrost\bifrost-desktop.exe")
            )],
        ),
        Some((
            801,
            PathBuf::from(r"c:\users\u\appdata\local\bifrost\bifrost-desktop.exe")
        ))
    );
}

#[test]
fn desktop_owned_interactive_upgrade_requires_desktop_convergence() {
    let desktop_runtime = RuntimeInfo::new(123, 19900, None, None, RuntimeStartMode::Desktop);
    let interactive_desktop =
        UpgradeBehavior::interactive(false, false).for_runtime_owner(Some(&desktop_runtime));
    assert!(!interactive_desktop.restart_proxy);
    assert!(
        interactive_desktop.require_desktop_app_update,
        "Desktop-owned interactive upgrades must require Desktop convergence to avoid split state"
    );

    let skip_app_desktop =
        UpgradeBehavior::interactive(true, false).for_runtime_owner(Some(&desktop_runtime));
    assert!(!skip_app_desktop.require_desktop_app_update);
}

#[test]
fn prepared_desktop_package_cleans_only_owned_temp_files_and_formats_args() {
    let temp = tempfile::tempdir().expect("tempdir");
    let owned = temp.path().join("owned.dmg");
    let external = temp.path().join("external.dmg");
    fs::write(&owned, b"owned").expect("write owned");
    fs::write(&external, b"external").expect("write external");

    let args = post_upgrade_desktop_app_args_with_package(
        "0.0.215",
        Some(Path::new("/Applications")),
        DesktopCompanionMode::CallerManaged,
        Some(&owned),
    );
    assert!(args
        .windows(2)
        .any(|w| w[0] == "--package" && w[1] == owned.to_string_lossy()));

    {
        let _owned_guard = PreparedDesktopPackage::new(owned.clone(), true);
        let _external_guard = PreparedDesktopPackage::new(external.clone(), false);
        assert!(owned.exists());
        assert!(external.exists());
    }
    assert!(
        !owned.exists(),
        "owned temp desktop package must be cleaned on drop"
    );
    assert!(
        external.exists(),
        "caller-owned desktop package must be preserved"
    );

    // When a Windows deferred desktop install guard is active, the staged temp
    // installer must be retained for the desktop restart handoff helper.
    let pending_data_dir = temp.path().join("pending-data");
    fs::create_dir_all(&pending_data_dir).expect("pending data dir");
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    fs::write(
        pending_data_dir.join("desktop-upgrade-pending-install.json"),
        serde_json::json!({
            "schema_version": 1,
            "created_at_ms": now_ms,
            "package_path": owned.display().to_string(),
            "target_version": "0.0.215",
            "package_owned_by_updater": false
        })
        .to_string(),
    )
    .expect("write pending install guard");
    let retained = temp.path().join("deferred.msi");
    fs::write(&retained, b"msi").expect("write deferred msi");
    {
        let mut guard = PreparedDesktopPackage::new(retained.clone(), true);
        guard.retain_if_pending_desktop_install(&pending_data_dir);
    }
    assert!(
        retained.exists(),
        "pending Windows desktop handoff must retain staged temp installer"
    );
    let mut failed_guard = PreparedDesktopPackage::new(temp.path().join("failed.msi"), true);
    fs::write(failed_guard.path(), b"msi").expect("write failed msi");
    retain_prepared_desktop_package_if_pending(Some(&mut failed_guard), false);
    let failed_path = failed_guard.path().to_path_buf();
    drop(failed_guard);
    assert!(
        !failed_path.exists(),
        "failed companion run must still clean owned temp installer"
    );
    retain_prepared_desktop_package_if_pending(None, true);
}

#[cfg(unix)]
#[test]
fn verify_cli_keeping_backup_retains_backup_for_post_companion_rollback() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("bifrost");
    let backup = binary_backup_path(&target);
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.213'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.214'\n").expect("write new cli");
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).expect("chmod backup");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");

    verify_installed_cli_target_version_keeping_backup(&target, "0.0.214")
        .expect("matching version passes while keeping backup");
    assert!(
        backup.exists(),
        "backup must remain for Desktop failure rollback"
    );

    restore_binary_backup_best_effort(&target);
    let restored = fs::read_to_string(&target).expect("read restored binary");
    assert!(restored.contains("0.0.213"));
    assert!(!backup.exists());

    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.213'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.999'\n").expect("write wrong cli");
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).expect("chmod backup");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");
    assert!(verify_installed_cli_target_version_keeping_backup(&target, "0.0.214").is_err());
    assert!(fs::read_to_string(&target).unwrap().contains("0.0.213"));
}

#[test]
fn relaunch_marker_helper_respects_existing_marker_and_cleans_only_unchanged_payload() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app_path = temp.path().join("Bifrost.app");
    let marker_path = temp.path().join("desktop-upgrade-relaunch.json");

    fs::write(&marker_path, r#"{"existing":true}"#).expect("write existing marker");
    assert_eq!(
        write_relaunch_marker_for_running_desktop(temp.path(), &app_path, "0.0.214")
            .expect("check existing marker"),
        None
    );
    cleanup_relaunch_marker_if_unchanged(temp.path(), r#"{"different":true}"#);
    assert!(marker_path.exists());
    cleanup_relaunch_marker_if_unchanged(temp.path(), r#"{"existing":true}"#);
    assert!(!marker_path.exists());
}

#[cfg(unix)]
#[test]
fn finalize_installed_cli_upgrade_rolls_back_on_desktop_owned_companion_failure() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("bifrost");
    let backup = binary_backup_path(&target);
    let runtime = RuntimeInfo::new(123, 19900, None, None, RuntimeStartMode::Desktop);
    let desktop_behavior =
        UpgradeBehavior::interactive(false, false).for_runtime_owner(Some(&runtime));

    // Failure path: backup is restored so CLI and Desktop do not split.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.213'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.214'\n").expect("write new cli");
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).expect("chmod backup");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");
    let err =
        finalize_installed_cli_upgrade(&target, "0.0.214", desktop_behavior, false, true, || {
            Err(BifrostError::Config("desktop install failed".to_string()))
        })
        .expect_err("desktop companion failure must propagate");
    assert!(err.to_string().contains("desktop install failed"));
    assert!(fs::read_to_string(&target).unwrap().contains("0.0.213"));
    assert!(!backup.exists());

    // Failure path AFTER Desktop already reached target (e.g. relaunch failure):
    // do NOT roll back the CLI alone, which would create an old-CLI / new-Desktop split.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.213'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.214'\n").expect("write new cli");
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).expect("chmod backup");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");
    let relaunch_err = finalize_installed_cli_upgrade_with_desktop_check(
        &target,
        "0.0.214",
        desktop_behavior,
        false,
        true,
        || Err(BifrostError::Config("desktop relaunch failed".to_string())),
        || true,
    )
    .expect_err("relaunch failure must still propagate");
    assert!(relaunch_err.to_string().contains("desktop relaunch failed"));
    assert!(
        fs::read_to_string(&target).unwrap().contains("0.0.214"),
        "CLI must stay at target version once Desktop already reached target"
    );
    assert!(!backup.exists());

    // Success path: backup is cleaned up after companion succeeds.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.213'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.214'\n").expect("write new cli");
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).expect("chmod backup");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");
    finalize_installed_cli_upgrade(&target, "0.0.214", desktop_behavior, false, true, || Ok(()))
        .expect("desktop companion success cleans backup");
    assert!(fs::read_to_string(&target).unwrap().contains("0.0.214"));
    assert!(!backup.exists());

    // Non-desktop & node package manager paths do not keep a backup.
    finalize_installed_cli_upgrade(
        &target,
        "0.0.214",
        UpgradeBehavior::interactive(true, true),
        true,
        false,
        || Ok(()),
    )
    .expect("node package manager verification succeeds");
    finalize_installed_cli_upgrade(
        &target,
        "0.0.214",
        UpgradeBehavior::interactive(true, true),
        false,
        false,
        || Ok(()),
    )
    .expect("non-desktop manual verification succeeds");
}

#[test]
fn prepare_desktop_package_early_returns_are_cross_platform() {
    let _guard = crate::commands::UPGRADE_ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_app_dir = env::var_os("BIFROST_APP_INSTALL_DIR");
    let prev_pkg = env::var_os("BIFROST_APP_UPGRADE_TEST_PACKAGE");
    env::set_var("BIFROST_APP_INSTALL_DIR", temp.path());
    env::remove_var("BIFROST_APP_UPGRADE_TEST_PACKAGE");

    let behavior = UpgradeBehavior::interactive(false, false);
    assert!(
        prepare_desktop_package_before_cli_mutation("99.0.1", behavior, false)
            .unwrap()
            .is_none()
    );
    assert!(prepare_desktop_package_before_cli_mutation(
        "99.0.1",
        UpgradeBehavior::interactive(true, false),
        true,
    )
    .unwrap()
    .is_none());
    assert!(
        prepare_desktop_package_before_cli_mutation("99.0.1", behavior, true)
            .unwrap()
            .is_none()
    );
    let override_pkg = temp.path().join("override.pkg");
    env::set_var("BIFROST_APP_UPGRADE_TEST_PACKAGE", &override_pkg);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        fs::create_dir_all(resolve_desktop_app_path(temp.path())).unwrap();
        // A detected app should also check bundle safety before the test
        // package override early return, including on non-desktop hosts.
        assert!(
            prepare_desktop_package_before_cli_mutation("99.0.1", behavior, true)
                .unwrap()
                .is_none()
        );
    }
    let (resolved, owned) =
        crate::commands::app::download_desktop_package_for_companion("99.0.1", "cli-upgrade")
            .expect("override package resolves cross-platform");
    assert_eq!(resolved, override_pkg);
    assert!(!owned);

    match prev_app_dir {
        Some(v) => env::set_var("BIFROST_APP_INSTALL_DIR", v),
        None => env::remove_var("BIFROST_APP_INSTALL_DIR"),
    }
    match prev_pkg {
        Some(v) => env::set_var("BIFROST_APP_UPGRADE_TEST_PACKAGE", v),
        None => env::remove_var("BIFROST_APP_UPGRADE_TEST_PACKAGE"),
    }
}

#[cfg(target_os = "macos")]
#[test]
fn prepare_desktop_package_and_relaunch_marker_cover_live_runtime_and_download() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    const CHILD_ENV: &str = "BIFROST_TEST_PREPARE_DESKTOP_PACKAGE_CHILD";
    const TEST_NAME: &str = "commands::upgrade::tests::upgrade_recovery::prepare_desktop_package_and_relaunch_marker_cover_live_runtime_and_download";
    if env::var(CHILD_ENV).ok().as_deref() != Some("1") {
        let status = Command::new(env::current_exe().expect("test exe"))
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env_remove(bifrost_core::EXTERNAL_CLI_WORKER_ENV)
            .status()
            .expect("spawn isolated prepare desktop test");
        assert!(status.success(), "isolated prepare desktop test failed");
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("data");
    let app_dir = temp.path().join("apps");
    fs::create_dir_all(&data_dir).expect("data dir");
    fs::create_dir_all(&app_dir).expect("app dir");
    env::set_var("BIFROST_DATA_DIR", &data_dir);
    env::set_var("BIFROST_APP_INSTALL_DIR", &app_dir);
    env::remove_var("BIFROST_APP_UPGRADE_TEST_PACKAGE");

    let behavior = UpgradeBehavior::interactive(false, false);
    assert!(
        prepare_desktop_package_before_cli_mutation("99.0.1", behavior, false)
            .unwrap()
            .is_none()
    );
    assert!(
        prepare_desktop_package_before_cli_mutation("99.0.1", behavior, true)
            .unwrap()
            .is_none()
    );

    let app_path = app_dir.join("Bifrost.app");
    fs::create_dir_all(app_path.join("Contents")).expect("create app contents");
    fs::write(
        app_path.join("Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>99.0.1</string></dict></plist>"#,
    )
    .expect("write current plist");
    assert!(
        prepare_desktop_package_before_cli_mutation("99.0.1", behavior, true)
            .unwrap()
            .is_none()
    );

    fs::write(
        app_path.join("Contents/Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.0.1</string></dict></plist>"#,
    )
    .expect("write older plist");

    env::set_var(
        "BIFROST_APP_UPGRADE_TEST_PACKAGE",
        temp.path().join("override.dmg"),
    );
    assert!(
        prepare_desktop_package_before_cli_mutation("99.0.1", behavior, true)
            .unwrap()
            .is_none()
    );
    let (override_path, owned) =
        crate::commands::app::download_desktop_package_for_companion("99.0.1", "cli-upgrade")
            .expect("override package returns caller-owned path");
    assert!(!owned);
    assert!(override_path.ends_with("override.dmg"));
    env::remove_var("BIFROST_APP_UPGRADE_TEST_PACKAGE");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind download mock");
    let dl_port = listener.local_addr().expect("addr").port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept download");
        let mut buf = [0_u8; 1024];
        let _ = stream.read(&mut buf);
        let body = b"fake-dmg-payload";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(resp.as_bytes()).expect("headers");
        stream.write_all(body).expect("body");
    });
    env::set_var("BIFROST_UPGRADE_TEST_ALLOW_RELEASE_OVERRIDES", "1");
    env::set_var(
        "BIFROST_APP_UPGRADE_TEST_URL",
        format!("http://127.0.0.1:{dl_port}/bifrost-desktop.dmg"),
    );
    let prepared = prepare_desktop_package_before_cli_mutation("99.0.1", behavior, true)
        .expect("prepare downloads package")
        .expect("prepared desktop package");
    server.join().expect("join download mock");
    let downloaded_path = prepared.path().to_path_buf();
    assert!(downloaded_path.is_file());
    drop(prepared);
    assert!(!downloaded_path.exists());

    // Live runtime relaunch marker write test.
    assert!(
        write_relaunch_marker_for_running_desktop(&data_dir, &app_path, "99.0.1")
            .unwrap()
            .is_none()
    );
    let admin = TcpListener::bind("127.0.0.1:0").expect("bind live runtime");
    let admin_port = admin.local_addr().expect("admin port").port();
    let pid = std::process::id();
    let fingerprint = bifrost_storage::data_dir_fingerprint_for(&data_dir);
    let runtime = RuntimeInfo::new(
        pid,
        admin_port,
        None,
        Some("127.0.0.1".to_string()),
        RuntimeStartMode::Desktop,
    );
    write_runtime_info(&runtime).expect("write live runtime");
    let admin_thread = thread::spawn(move || {
        let (mut stream, _) = admin.accept().expect("accept overview");
        let mut buf = [0_u8; 2048];
        let _ = stream.read(&mut buf);
        let body = format!(
            r#"{{"server":{{"port":{admin_port}}},"system":{{"pid":{pid},"uptime_secs":1,"version":"0.0.1","data_dir_fingerprint":"{fingerprint}"}}}}"#
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).expect("write overview");
    });
    let payload = write_relaunch_marker_for_running_desktop(&data_dir, &app_path, "99.0.1")
        .expect("write relaunch marker")
        .expect("marker payload");
    admin_thread.join().expect("join admin");
    let parsed: serde_json::Value = serde_json::from_str(&payload).expect("parse marker");
    assert_eq!(parsed["target_version"], "99.0.1");
    assert_eq!(parsed["old_core_pid"], pid);
    cleanup_relaunch_marker_if_unchanged(&data_dir, &payload);
    assert!(!data_dir.join("desktop-upgrade-relaunch.json").exists());

    // Background (Admin-delegated) upgrade on a CLI-owned daemon must ALSO
    // pre-download the Desktop package before mutating CLI/restarting daemon.
    let bg_listener = TcpListener::bind("127.0.0.1:0").expect("bind bg download mock");
    let bg_port = bg_listener.local_addr().expect("bg port").port();
    let bg_server = thread::spawn(move || {
        let (mut stream, _) = bg_listener.accept().expect("accept bg download");
        let mut buf = [0_u8; 2048];
        let _ = stream.read(&mut buf);
        let body = b"fake-bg-dmg-bytes";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(resp.as_bytes()).expect("write bg header");
        stream.write_all(body).expect("write bg body");
    });
    env::set_var(
        "BIFROST_APP_UPGRADE_TEST_URL",
        format!("http://127.0.0.1:{bg_port}/bifrost-desktop.dmg"),
    );
    let bg_prepared =
        prepare_desktop_package_before_cli_mutation("99.0.1", UpgradeBehavior::background(), false)
            .expect("background prepare downloads package for CLI-owned daemon")
            .expect("background prepared desktop package");
    bg_server.join().expect("join bg download mock");
    assert!(bg_prepared.path().is_file());
    drop(bg_prepared);
}

#[cfg(unix)]
#[test]
fn deferred_app_managed_cli_restart_rolls_back_on_desktop_failure_and_commits_on_success() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("bifrost");
    let backup = binary_backup_path(&target);

    // 1. Desktop install failure before reaching target restores CLI backup without restarting proxy.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.217'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.218'\n").expect("write new cli");
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o755)).expect("chmod backup");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");
    let deferred = DeferredAppManagedCliRestart::new_for_test(target.clone(), true, true);
    deferred.rollback_after_desktop_failure(false);
    assert!(fs::read_to_string(&target).unwrap().contains("0.0.217"));
    assert!(!backup.exists());

    // 2. Desktop failure AFTER reaching target keeps new CLI and cleans up backup.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.217'\n").expect("write old backup");
    fs::write(&target, "#!/bin/sh\necho 'bifrost 0.0.218'\n").expect("write new cli");
    let deferred = DeferredAppManagedCliRestart::new_for_test(target.clone(), true, true);
    deferred.rollback_after_desktop_failure(true);
    assert!(fs::read_to_string(&target).unwrap().contains("0.0.218"));
    assert!(!backup.exists());

    // 3. No-backup rollback is a safe no-op.
    let no_backup = DeferredAppManagedCliRestart::new_for_test(target.clone(), false, true);
    no_backup.rollback_after_desktop_failure(false);
    assert!(fs::read_to_string(&target).unwrap().contains("0.0.218"));

    // 4. Commit cleans backup and invokes restart_proxy only when should_restart_proxy is true.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.217'\n").expect("write old backup");
    let restarted = std::cell::Cell::new(false);
    let deferred = DeferredAppManagedCliRestart::new_for_test(target.clone(), true, true);
    deferred
        .commit_with(|exe| {
            assert_eq!(exe, target.as_path());
            restarted.set(true);
            Ok(())
        })
        .expect("commit with restart");
    assert!(restarted.get());
    assert!(!backup.exists());

    let skipped = std::cell::Cell::new(false);
    let desktop_owned_deferred =
        DeferredAppManagedCliRestart::new_for_test(target.clone(), false, false);
    desktop_owned_deferred
        .commit_with(|_| {
            skipped.set(true);
            Ok(())
        })
        .expect("commit without restart");
    assert!(!skipped.get());

    // 5. Exercise verify_and_defer_app_managed_cli_upgrade across backup/no-backup/npm branches.
    fs::write(&backup, "#!/bin/sh\necho 'bifrost 0.0.217'\n").expect("write old backup");
    fs::write(
        &target,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'bifrost 0.0.218'; fi\nexit 0\n",
    )
    .expect("write new cli");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod target");
    let with_backup =
        verify_and_defer_app_managed_cli_upgrade(target.clone(), "0.0.218", false, true)
            .expect("verify with backup");
    assert!(with_backup.has_backup);
    assert!(with_backup.should_restart_proxy);
    assert!(
        backup.exists(),
        "backup must stay until Desktop install succeeds"
    );
    fs::remove_file(&backup).expect("remove backup");

    let without_backup =
        verify_and_defer_app_managed_cli_upgrade(target.clone(), "0.0.218", false, false)
            .expect("verify without backup");
    assert!(!without_backup.has_backup);

    let npm_deferred =
        verify_and_defer_app_managed_cli_upgrade(target.clone(), "0.0.218", true, true)
            .expect("verify npm deferred");
    assert!(!npm_deferred.has_backup);

    // 6. Exercise handle_app_managed_upgrade_before_desktop_install on current version (already-latest path).
    let already_latest =
        handle_app_managed_upgrade_before_desktop_install(env!("CARGO_PKG_VERSION").to_string())
            .expect("already-latest deferred upgrade");
    if let Some(deferred) = already_latest {
        assert!(!deferred.has_backup);
    }
}

#[test]
fn external_and_nested_mcp_require_individual_verification_even_without_shell() {
    let app = PathBuf::from("/Applications/Bifrost.app");
    let shell = app.join("Contents/MacOS/bifrost-desktop");
    let cli = app.join("Contents/Resources/resources/bin/bifrost");
    assert_eq!(
        select_running_desktop_process(&app, 999, false, vec![(20, cli.clone())]),
        None
    );
    assert_eq!(
        select_running_desktop_process(
            &app,
            999,
            false,
            vec![(20, cli.clone()), (10, shell.clone())]
        ),
        Some((10, shell.clone()))
    );

    let process = |pid, parent, start_time, independent_mcp, executable| BundleProcess {
        pid,
        parent,
        start_time,
        independent_mcp,
        executable,
    };
    let mut processes = vec![
        process(10, None, 1, false, Some(shell)),
        process(11, Some(10), 2, false, Some(cli.clone())),
        process(20, Some(30), 3, true, Some(cli.clone())),
        process(21, Some(11), 3, true, Some(cli.clone())),
        process(30, None, 1, false, Some(PathBuf::from("/opt/codex"))),
        process(999, None, 4, false, Some(cli)),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 999, &processes, true),
        vec![20, 21]
    );
    assert_eq!(
        macos_bundle_blockers(&app, 999, &processes, false),
        vec![10, 11, 20, 21]
    );
    processes.retain(|p| p.pid != 10 && p.pid != 11);
    assert_eq!(
        macos_bundle_blockers(&app, 999, &processes, false),
        vec![20, 21]
    );
}

#[test]
fn partial_desktop_shutdown_failure_relaunches_only_missing_shell() {
    use std::cell::Cell;
    let app = PathBuf::from("/Applications/Bifrost.app");
    let called = Cell::new(0);
    let error = restore_desktop_after_shutdown_failure(
        &app,
        BifrostError::Config("external MCP still running".into()),
        |_| false,
        |path| {
            assert_eq!(path, app);
            called.set(called.get() + 1);
            Ok(())
        },
        || Ok(()),
    );
    assert_eq!(called.get(), 1);
    assert!(error.to_string().contains("external MCP still running"));
    let error = restore_desktop_after_shutdown_failure(
        &app,
        BifrostError::Config("timeout".into()),
        |_| true,
        |_| panic!("must not duplicate a live shell"),
        || Err(BifrostError::Config("core is gone".into())),
    );
    assert!(error.to_string().contains("timeout"));
    assert!(error.to_string().contains("core is gone"));
    assert!(error.to_string().contains("runtime recovery not verified"));
    let error = restore_desktop_after_shutdown_failure(
        &app,
        BifrostError::Config("timeout".into()),
        |_| false,
        |_| Err(BifrostError::Config("open failed".into())),
        || Err(BifrostError::Config("core is gone".into())),
    );
    assert!(error.to_string().contains("timeout"));
    assert!(error.to_string().contains("open failed"));
}

#[test]
fn runtime_recovery_requires_original_port_and_owner_not_just_shell_liveness() {
    let expected = RuntimeInfo::new(100, 19876, None, None, RuntimeStartMode::Desktop)
        .with_system_proxy(true, "");
    let mut recorded = expected.clone();
    recorded.pid = 101;
    let mut observed = recorded.clone();
    observed.start_mode = RuntimeStartMode::Unknown;
    assert!(recovery_runtime_matches(&expected, &observed, &recorded));
    recorded.port = 19877;
    assert!(!recovery_runtime_matches(&expected, &observed, &recorded));
    recorded.port = expected.port;
    recorded.start_mode = RuntimeStartMode::Daemon;
    assert!(!recovery_runtime_matches(&expected, &observed, &recorded));
    recorded.start_mode = RuntimeStartMode::Desktop;
    recorded.system_proxy_enabled = Some(false);
    assert!(!recovery_runtime_matches(&expected, &observed, &recorded));
    recorded.system_proxy_enabled = Some(true);
    observed.pid = 102;
    assert!(!recovery_runtime_matches(&expected, &observed, &recorded));
}

#[test]
fn malformed_or_reused_bundle_parent_chains_fail_closed() {
    let app = PathBuf::from("/Applications/Bifrost.app");
    let shell = app.join("Contents/MacOS/bifrost-desktop");
    let cli = app.join("Contents/Resources/resources/bin/bifrost");
    let entry = |pid, parent, start_time, executable| BundleProcess {
        pid,
        parent,
        start_time,
        independent_mcp: false,
        executable,
    };
    let processes = [
        entry(10, None, 4, Some(shell)),
        entry(11, Some(10), 2, Some(cli.clone())), // parent PID reused
        entry(12, Some(12), 2, Some(cli.clone())), // self-loop
        entry(13, Some(99), 2, Some(cli.clone())), // parent missing
        entry(14, Some(15), 2, Some(cli.clone())), // cycle with equal timestamps
        entry(15, Some(14), 2, None),
        entry(16, None, 2, Some(cli)), // orphaned
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 999, &processes, true),
        vec![11, 12, 13, 14, 16]
    );
}

#[test]
fn recovery_snapshot_requires_live_admin_identity_not_just_runtime_file() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    const CHILD: &str = "BIFROST_TEST_DESKTOP_RUNTIME_SNAPSHOT_CHILD";
    const NAME: &str = "commands::upgrade::tests::upgrade_recovery::recovery_snapshot_requires_live_admin_identity_not_just_runtime_file";
    if env::var(CHILD).ok().as_deref() != Some("1") {
        let status = Command::new(env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    env::set_var("BIFROST_DATA_DIR", dir.path());
    assert!(capture_desktop_runtime_for_recovery().is_none());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pid = std::process::id();
    let fingerprint = bifrost_storage::data_dir_fingerprint();
    let server = thread::spawn(move || {
        // Serve two real localhost admin probes with the same actual owner.
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut buf = [0_u8; 4096];
            let _ = stream.read(&mut buf).unwrap();
            let body = serde_json::json!({
                "server": {"port": port},
                "system": {"pid": pid, "uptime_secs": 1, "version": "0.0.1",
                    "data_dir_fingerprint": fingerprint}
            })
            .to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let mut recorded = RuntimeInfo::new(pid, port, None, None, RuntimeStartMode::Desktop);
    write_runtime_info(&recorded).unwrap();
    let actual = capture_desktop_runtime_for_recovery().expect("live verified runtime");
    assert_eq!(actual.pid, pid);
    assert_eq!(actual.port, port);
    recorded.pid = pid.wrapping_add(1).max(1);
    write_runtime_info(&recorded).unwrap();
    assert!(
        capture_desktop_runtime_for_recovery().is_none(),
        "stale PID cannot be adopted"
    );
    server.join().unwrap();
    assert!(
        capture_desktop_runtime_for_recovery().is_none(),
        "dead admin cannot be adopted"
    );
}

#[test]
fn independent_bundle_role_uses_argv_and_fails_closed_when_unavailable() {
    use std::ffi::{OsStr, OsString};
    let app = PathBuf::from("/Applications/Bifrost.app");
    let shell = app.join("Contents/MacOS/bifrost-desktop");
    let cli = app.join("Contents/Resources/resources/bin/bifrost");
    let name = OsStr::new("bifrost");
    let args = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
    assert!(macos_independent_bundle_user(
        &app,
        Some(&cli),
        name,
        &args(&["bifrost", "mcp", "--mode", "repl"]),
    ));
    assert!(macos_independent_bundle_user(
        &app,
        Some(&cli),
        OsStr::new("Bifrost MCP"),
        &args(&["bifrost"]),
    ));
    assert!(macos_independent_bundle_user(&app, Some(&cli), name, &[]));
    assert!(!macos_independent_bundle_user(
        &app,
        Some(&cli),
        name,
        &args(&["bifrost", "start", "--port", "19876"]),
    ));
    assert!(!macos_independent_bundle_user(
        &app,
        Some(&shell),
        name,
        &[]
    ));
    assert!(!macos_independent_bundle_user(
        &app,
        Some(Path::new("/opt/codex")),
        name,
        &args(&["codex", "mcp"]),
    ));
    assert!(!macos_independent_bundle_user(&app, None, name, &[]));
}

#[test]
fn macos_bundle_blockers_exempts_waiting_parent_cli_without_weakening_shell_or_mcp_guards() {
    let app = PathBuf::from("/Applications/Bifrost.app");
    let shell = app.join("Contents/MacOS/bifrost-desktop");
    let cli = app.join("Contents/Resources/resources/bin/bifrost");
    let entry = |pid, parent, start_time, independent_mcp, executable| BundleProcess {
        pid,
        parent,
        start_time,
        independent_mcp,
        executable,
    };

    // 1. Bundled `bifrost upgrade` (PID 100) waiting on child `bifrost app upgrade` (PID 200),
    // including across a non-bundle wrapper process (PID 150), must not self-block.
    let direct_parent = [
        entry(100, None, 10, false, Some(cli.clone())),
        entry(200, Some(100), 11, false, Some(cli.clone())),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &direct_parent, true),
        Vec::<u32>::new()
    );
    assert_eq!(
        macos_bundle_blockers(&app, 200, &direct_parent, false),
        Vec::<u32>::new()
    );

    let wrapped_parent = [
        entry(100, None, 10, false, Some(cli.clone())),
        entry(150, Some(100), 11, false, Some(PathBuf::from("/bin/sh"))),
        entry(200, Some(150), 12, false, Some(cli.clone())),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &wrapped_parent, true),
        Vec::<u32>::new()
    );
    assert_eq!(
        macos_bundle_blockers(&app, 200, &wrapped_parent, false),
        Vec::<u32>::new()
    );

    // 2. When `allow_shell_descendants == false`, `bifrost-desktop` in the ancestor chain
    // is still intercepted even though the intermediate bundled CLI parent is exempt.
    let shell_ancestor = [
        entry(10, None, 5, false, Some(shell)),
        entry(100, Some(10), 10, false, Some(cli.clone())),
        entry(200, Some(100), 11, false, Some(cli.clone())),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &shell_ancestor, true),
        Vec::<u32>::new()
    );
    assert_eq!(
        macos_bundle_blockers(&app, 200, &shell_ancestor, false),
        vec![10]
    );

    // 3. Independent MCP processes (even in the ancestor chain) and non-ancestor bundled CLI
    // processes remain blockers.
    let mixed = [
        entry(90, None, 8, true, Some(cli.clone())), // independent MCP ancestor
        entry(100, Some(90), 10, false, Some(cli.clone())), // waiting parent CLI
        entry(200, Some(100), 11, false, Some(cli.clone())), // self
        entry(300, Some(999), 12, true, Some(cli.clone())), // unrelated external MCP
        entry(400, Some(100), 12, false, Some(cli.clone())), // sibling bundled CLI
        entry(401, None, 12, false, Some(cli.clone())), // unrelated bundled CLI
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &mixed, true),
        vec![90, 300, 400, 401]
    );
    assert_eq!(
        macos_bundle_blockers(&app, 200, &mixed, false),
        vec![90, 300, 400, 401]
    );

    // 4. Reused parent PID (`parent.start_time > current.start_time`) fails closed.
    let reused_parent = [
        entry(100, None, 99, false, Some(cli.clone())),
        entry(200, Some(100), 11, false, Some(cli.clone())),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &reused_parent, false),
        vec![100]
    );

    // 5. Root self-parent (e.g. macOS kernel_task pid 0 -> ppid 0) and cycles terminate safely.
    let root_and_cyclic = [
        entry(0, Some(0), 0, false, None),
        entry(1, Some(0), 1, false, Some(PathBuf::from("/sbin/launchd"))),
        entry(100, Some(1), 10, false, Some(cli.clone())),
        entry(200, Some(100), 11, false, Some(cli.clone())),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &root_and_cyclic, false),
        Vec::<u32>::new()
    );
    let cyclic = [
        entry(100, Some(200), 10, false, Some(cli.clone())),
        entry(200, Some(100), 10, false, Some(cli.clone())),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &cyclic, false),
        Vec::<u32>::new()
    );
    let ancestor_cycle = [
        entry(100, Some(101), 10, false, Some(cli.clone())),
        entry(101, Some(100), 10, false, Some(PathBuf::from("/bin/sh"))),
        entry(200, Some(100), 11, false, Some(cli)),
    ];
    assert_eq!(
        macos_bundle_blockers(&app, 200, &ancestor_cycle, false),
        Vec::<u32>::new()
    );
}
