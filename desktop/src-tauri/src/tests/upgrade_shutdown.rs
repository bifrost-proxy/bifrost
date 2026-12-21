use super::super::{
    abort_cancelled_upgrade_relaunch, clear_upgrade_relaunch_marker_if_owned, current_time_millis,
    decide_upgrade_relaunch_helper_action, desktop_upgrade_relaunch_marker_path,
    upgrade_relaunch_marker_matches_owner, wait_for_backend_shutdown_until,
    wait_for_process_exit_until, wait_for_upgrade_handoff_release_for_helper,
    write_upgrade_relaunch_marker, DesktopUpgradeRelaunchMarker, UpgradeHandoffReleaseState,
    UpgradeRelaunchHelperDecision, DESKTOP_UPGRADE_RELAUNCH_SCHEMA_VERSION,
};
use super::{spawn_persistent_health_server, test_backend_state};
use bifrost_core::upgrade_progress::{
    read_progress, write_progress, UpgradePhase, UpgradeProgress,
};
use std::process::Command;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

fn sample_marker(old_app_pid: u32, old_core_pid: Option<u32>) -> DesktopUpgradeRelaunchMarker {
    DesktopUpgradeRelaunchMarker {
        schema_version: DESKTOP_UPGRADE_RELAUNCH_SCHEMA_VERSION,
        created_at_ms: current_time_millis(),
        old_app_pid,
        old_core_pid,
        observed_external_core_pid: None,
        proxy_port: 9900,
        app_target: "/Applications/Bifrost.app".to_string(),
        target_version: Some("0.0.208".to_string()),
        pending_install: None,
        rollback: None,
    }
}

#[test]
fn cancelled_upgrade_shutdown_terminates_helper_clears_marker_and_marks_progress_failed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let state = test_backend_state(temp.path().to_path_buf(), 9900, true, None);
    let marker = sample_marker(std::process::id(), Some(4242));
    let marker_path =
        write_upgrade_relaunch_marker(temp.path(), &marker).expect("write relaunch marker");
    write_progress(
        temp.path(),
        &UpgradeProgress::new(
            UpgradePhase::Restarting,
            "Waiting for desktop shell to restart...",
        )
        .with_target(Some("0.0.208".to_string()))
        .with_source(Some("desktop".to_string())),
    );

    #[cfg(windows)]
    let helper = Command::new("powershell")
        .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
        .spawn()
        .expect("spawn helper");
    #[cfg(not(windows))]
    let helper = Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn helper");
    let helper_pid = helper.id();
    *state.upgrade_relaunch_helper.lock().expect("helper lock") = Some(helper);

    assert!(abort_cancelled_upgrade_relaunch(
        &state,
        "backend stop command exited with status 1"
    ));
    assert!(
        !marker_path.exists(),
        "owned upgrade relaunch marker must be removed when shutdown is cancelled"
    );
    assert!(
        state
            .upgrade_relaunch_helper
            .lock()
            .expect("helper lock")
            .is_none(),
        "cancelled helper handle must be consumed and reaped"
    );
    assert!(
        !super::super::process_is_running(helper_pid),
        "cancelled relaunch helper must not stay alive waiting 90s"
    );
    let progress = read_progress(temp.path());
    assert_eq!(progress.phase, UpgradePhase::Failed);
    assert_eq!(progress.target_version.as_deref(), Some("0.0.208"));
    assert!(progress
        .error
        .as_deref()
        .is_some_and(|err| err.contains("backend stop command exited with status 1")));
}

#[test]
fn cancelled_normal_shutdown_does_not_touch_foreign_upgrade_marker_or_progress() {
    let temp = tempfile::tempdir().expect("tempdir");
    let state = test_backend_state(temp.path().to_path_buf(), 9900, true, None);
    let foreign_pid = std::process::id().wrapping_add(10_000).max(1);
    let marker = sample_marker(foreign_pid, Some(9999));
    let marker_path =
        write_upgrade_relaunch_marker(temp.path(), &marker).expect("write foreign marker");
    write_progress(
        temp.path(),
        &UpgradeProgress::new(UpgradePhase::Completed, "previous update complete")
            .with_target(Some("0.0.207".to_string())),
    );

    assert!(!abort_cancelled_upgrade_relaunch(&state, "stop failed"));
    assert!(
        marker_path.exists(),
        "foreign upgrade marker must remain untouched"
    );
    assert!(!clear_upgrade_relaunch_marker_if_owned(
        temp.path(),
        std::process::id(),
        None,
    ));
    assert_eq!(read_progress(temp.path()).phase, UpgradePhase::Completed);

    // Same PID with a different created_at_ms distinguishes a newer relaunch attempt.
    let mut newer_attempt = sample_marker(std::process::id(), Some(9999));
    newer_attempt.created_at_ms = 2_000_000;
    let newer_path =
        write_upgrade_relaunch_marker(temp.path(), &newer_attempt).expect("write newer marker");
    assert_eq!(
        upgrade_relaunch_marker_matches_owner(&newer_path, std::process::id(), Some(1_000_000)),
        Some(false)
    );
    assert_eq!(
        upgrade_relaunch_marker_matches_owner(&newer_path, std::process::id(), Some(2_000_000)),
        Some(true)
    );
    assert!(!clear_upgrade_relaunch_marker_if_owned(
        temp.path(),
        std::process::id(),
        Some(1_000_000),
    ));
    assert!(newer_path.exists());
}

#[test]
fn upgrade_relaunch_helper_decision_refuses_launch_when_cancelled_or_unreleased() {
    let app_owned = sample_marker(100, Some(200));
    assert_eq!(
        decide_upgrade_relaunch_helper_action(
            &app_owned,
            UpgradeHandoffReleaseState {
                marker_cancelled: true,
                app_exited: false,
                core_exited: None,
                port_released: None,
            }
        ),
        UpgradeRelaunchHelperDecision::Cancelled
    );
    assert!(matches!(
        decide_upgrade_relaunch_helper_action(
            &app_owned,
            UpgradeHandoffReleaseState {
                marker_cancelled: false,
                app_exited: false,
                core_exited: Some(false),
                port_released: Some(false),
            }
        ),
        UpgradeRelaunchHelperDecision::Fail(reason) if reason.contains("PID 100")
    ));
    assert!(matches!(
        decide_upgrade_relaunch_helper_action(
            &app_owned,
            UpgradeHandoffReleaseState {
                marker_cancelled: false,
                app_exited: true,
                core_exited: Some(false),
                port_released: Some(true),
            }
        ),
        UpgradeRelaunchHelperDecision::Fail(reason) if reason.contains("PID 200")
    ));
    assert!(matches!(
        decide_upgrade_relaunch_helper_action(
            &app_owned,
            UpgradeHandoffReleaseState {
                marker_cancelled: false,
                app_exited: true,
                core_exited: Some(true),
                port_released: Some(false),
            }
        ),
        UpgradeRelaunchHelperDecision::Fail(reason) if reason.contains("9900")
    ));
    assert_eq!(
        decide_upgrade_relaunch_helper_action(
            &app_owned,
            UpgradeHandoffReleaseState {
                marker_cancelled: false,
                app_exited: true,
                core_exited: Some(true),
                port_released: Some(true),
            }
        ),
        UpgradeRelaunchHelperDecision::LaunchTarget
    );

    let cli_owned = sample_marker(100, None);
    assert_eq!(
        decide_upgrade_relaunch_helper_action(
            &cli_owned,
            UpgradeHandoffReleaseState {
                marker_cancelled: false,
                app_exited: true,
                core_exited: None,
                port_released: None,
            }
        ),
        UpgradeRelaunchHelperDecision::LaunchTarget
    );
}

#[test]
fn upgrade_relaunch_helper_wait_exits_promptly_when_marker_is_removed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let marker = sample_marker(std::process::id(), Some(std::process::id()));
    let marker_path =
        write_upgrade_relaunch_marker(temp.path(), &marker).expect("write relaunch marker");
    let remove_path = desktop_upgrade_relaunch_marker_path(temp.path());
    let remover = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        let _ = std::fs::remove_file(remove_path);
    });

    let started = Instant::now();
    let release = wait_for_upgrade_handoff_release_for_helper(temp.path(), &marker_path, &marker);
    remover.join().expect("join marker remover");

    assert!(release.marker_cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "helper must stop waiting immediately once the marker is cleared"
    );
    assert_eq!(
        wait_for_process_exit_until(0, Duration::from_millis(50), || false),
        (true, false)
    );

    // Backend port wait also stops immediately when cancellation flips.
    let stop_server = Arc::new(AtomicBool::new(false));
    let (port, handle) = spawn_persistent_health_server(Arc::clone(&stop_server));
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancelled);
    let flipper = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        cancel_flag.store(true, Ordering::SeqCst);
    });
    let port_wait_started = Instant::now();
    let result = wait_for_backend_shutdown_until(port, Duration::from_secs(10), || {
        cancelled.load(Ordering::SeqCst)
    });
    flipper.join().expect("join cancel flipper");
    stop_server.store(true, Ordering::SeqCst);
    let _ = handle.join();
    assert_eq!(result, (false, true));
    assert!(port_wait_started.elapsed() < Duration::from_secs(5));
}
