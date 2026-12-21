use super::super::markerless_preferred_backend_is_reusable;
use super::*;

fn spawn_one_shot_system_server(data_dir: &Path, pid: u32, version: &str) -> u16 {
    spawn_system_server(data_dir, pid, version, 1)
}

fn spawn_system_server(data_dir: &Path, pid: u32, version: &str, request_count: usize) -> u16 {
    spawn_system_server_on("127.0.0.1", data_dir, pid, version, request_count)
}

fn spawn_system_server_on(
    host: &str,
    data_dir: &Path,
    pid: u32,
    version: &str,
    request_count: usize,
) -> u16 {
    let listener = TcpListener::bind((host, 0)).expect("bind system server");
    let port = listener.local_addr().expect("system server addr").port();
    let data_dir_fingerprint = bifrost_storage::data_dir_fingerprint_for(data_dir);
    let body = format!(
        r#"{{"version":"{version}","pid":{pid},"data_dir_fingerprint":"{data_dir_fingerprint}"}}"#
    );
    thread::spawn(move || {
        for _ in 0..request_count {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buffer = [0_u8; 1024];
            let _ = stream.read(&mut buffer);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(), body
            );
            let _ = stream.write_all(response.as_bytes());
        }
    });
    port
}

#[test]
fn normal_startup_reuses_markerless_bifrost_only_on_the_preferred_port() {
    let identity = BackendSystemIdentity {
        version: "0.0.187".to_string(),
        pid: 456,
        data_dir_fingerprint: Some("same-data-dir".to_string()),
    };

    assert!(markerless_preferred_backend_is_reusable(
        false,
        19900,
        19900,
        Some(&identity),
        "same-data-dir",
        true,
    ));
    assert!(!markerless_preferred_backend_is_reusable(
        true,
        19900,
        19900,
        Some(&identity),
        "same-data-dir",
        true,
    ));
    assert!(!markerless_preferred_backend_is_reusable(
        false,
        19901,
        19900,
        Some(&identity),
        "same-data-dir",
        true,
    ));
    assert!(!markerless_preferred_backend_is_reusable(
        false,
        19900,
        19900,
        None,
        "same-data-dir",
        true,
    ));
    assert!(!markerless_preferred_backend_is_reusable(
        false,
        19900,
        19900,
        Some(&identity),
        "same-data-dir",
        false,
    ));

    let foreign_identity = BackendSystemIdentity {
        data_dir_fingerprint: Some("foreign-data-dir".to_string()),
        ..identity
    };
    assert!(!markerless_preferred_backend_is_reusable(
        false,
        19900,
        19900,
        Some(&foreign_identity),
        "same-data-dir",
        true,
    ));
}

#[test]
fn cli_owned_upgrade_relaunch_reuses_the_target_backend_even_when_pid_is_unchanged() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let target_port = spawn_one_shot_system_server(temp_dir.path(), 456, "0.0.156");
    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: super::super::current_time_millis(),
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(124),
        proxy_port: target_port,
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.156".to_string()),
        pending_install: None,
        rollback: None,
    };

    let (child, port) = ensure_backend_running(
        Path::new("/must-not-launch-a-second-core"),
        temp_dir.path(),
        "hybrid-upgrade-test",
        target_port,
        Some(&marker),
    )
    .expect("the relaunched App reuses the restarted CLI-owned core");
    assert!(child.is_none());
    assert_eq!(port, target_port);
    assert!(upgrade_relaunch_uses_external_cli_backend(&marker));
    assert!(
        !upgrade_handoff_requires_backend_release(&marker),
        "the relaunch helper must preserve a CLI-owned core while the updater restarts it"
    );

    let managed_marker = DesktopUpgradeRelaunchMarker {
        old_core_pid: Some(124),
        observed_external_core_pid: None,
        ..marker.clone()
    };
    assert!(
        !upgrade_relaunch_uses_external_cli_backend(&managed_marker),
        "an App-managed core still requires release and a fresh bundled child"
    );
    assert!(upgrade_handoff_requires_backend_release(&managed_marker));

    assert!(external_cli_backend_matches_handoff(
        &marker,
        &BackendSystemIdentity {
            version: "0.0.156".to_string(),
            pid: 124,
            data_dir_fingerprint: Some(bifrost_storage::data_dir_fingerprint_for(temp_dir.path(),)),
        }
    ));

    let old_version_port = spawn_one_shot_system_server(temp_dir.path(), 457, "0.0.155");
    let old_version_marker = DesktopUpgradeRelaunchMarker {
        proxy_port: old_version_port,
        ..marker.clone()
    };
    assert!(!wait_for_external_cli_backend(
        temp_dir.path(),
        &old_version_marker,
        Duration::ZERO
    ));

    let marker_without_target = DesktopUpgradeRelaunchMarker {
        target_version: None,
        ..marker
    };
    assert!(
        !external_cli_backend_matches_handoff(
            &marker_without_target,
            &BackendSystemIdentity {
                version: "0.0.156".to_string(),
                pid: 124,
                data_dir_fingerprint: Some(bifrost_storage::data_dir_fingerprint_for(
                    temp_dir.path(),
                )),
            }
        ),
        "legacy markers without a target version still require PID rotation"
    );
}

#[test]
fn failed_cli_owned_handoff_retries_without_another_thirty_second_wait() {
    use bifrost_core::upgrade_progress::{write_progress, UpgradePhase, UpgradeProgress};

    let temp_dir = tempfile::tempdir().expect("temp dir");
    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: super::super::current_time_millis(),
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(124),
        proxy_port: 19900,
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.163".to_string()),
        pending_install: None,
        rollback: None,
    };
    let progress = UpgradeProgress::new(
        UpgradePhase::Failed,
        "Desktop app updated but the new core failed to start",
    )
    .with_target(Some("0.0.163".to_string()))
    .with_error(Some(
        "CLI-owned backend did not restart on port 19900".to_string(),
    ));
    write_progress(temp_dir.path(), &progress);

    assert!(failed_cli_handoff_can_retry_immediately(&marker, &progress));
    assert_eq!(
        external_cli_handoff_wait(temp_dir.path(), &marker, Duration::from_secs(30)),
        Duration::ZERO
    );

    let legacy_marker = DesktopUpgradeRelaunchMarker {
        target_version: None,
        ..marker.clone()
    };
    assert!(
        failed_cli_handoff_can_retry_immediately(&legacy_marker, &progress),
        "a failed marker written by an older Desktop version must recover without another wait"
    );
    assert_eq!(
        external_cli_handoff_wait(temp_dir.path(), &legacy_marker, Duration::from_secs(30)),
        Duration::ZERO
    );

    let unrelated = UpgradeProgress::new(UpgradePhase::Failed, "different failure")
        .with_target(Some("0.0.163".to_string()))
        .with_error(Some("installer failed".to_string()));
    assert!(!failed_cli_handoff_can_retry_immediately(
        &marker, &unrelated
    ));
}

#[test]
fn cli_owned_upgrade_relaunch_preserves_wrong_version_core_owned_by_same_data_dir() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let target_port = spawn_system_server_on(
        super::super::BACKEND_BIND_HOST,
        temp_dir.path(),
        456,
        "0.0.162",
        2,
    );
    fs::write(
        temp_dir.path().join("runtime.json"),
        format!(r#"{{"pid":456,"port":{target_port},"runtime_start_mode":"daemon"}}"#),
    )
    .expect("write runtime marker");
    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: super::super::current_time_millis(),
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(456),
        proxy_port: target_port,
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.163".to_string()),
        pending_install: None,
        rollback: None,
    };

    let before = fs::read(temp_dir.path().join("runtime.json")).expect("runtime");
    let error = resolve_external_cli_backend_handoff(temp_dir.path(), &marker, Duration::ZERO)
        .err()
        .expect("CLI owner must remain responsible even when its old core is healthy");
    assert!(error
        .to_string()
        .contains("CLI-owned backend did not restart"));
    assert_eq!(
        fs::read(temp_dir.path().join("runtime.json")).unwrap(),
        before
    );
}

#[test]
fn healthy_target_backend_completes_and_clears_cli_upgrade_handoff() {
    use bifrost_core::upgrade_progress::{read_progress, UpgradePhase};

    let temp_dir = tempfile::tempdir().expect("temp dir");
    let port = spawn_one_shot_system_server(temp_dir.path(), 456, "0.0.163");
    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: super::super::current_time_millis(),
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(456),
        proxy_port: port,
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.163".to_string()),
        pending_install: None,
        rollback: None,
    };
    write_upgrade_relaunch_marker(temp_dir.path(), &marker).expect("write marker");
    let state = test_backend_state(
        temp_dir.path().to_path_buf(),
        port.saturating_add(1),
        false,
        Some("previous handoff failed".to_string()),
    );
    *state.upgrade_relaunch.lock().expect("marker lock") = Some(marker);

    assert!(clear_backend_unavailable_if_healthy(
        &state,
        "test observed recovered target backend",
    ));
    assert!(state.startup_ready.load(Ordering::SeqCst));
    assert_eq!(*state.port.lock().unwrap(), port);
    assert_ne!(*state.expected_port.lock().unwrap(), port);
    assert!(state
        .upgrade_relaunch
        .lock()
        .expect("marker lock")
        .is_none());
    assert!(!desktop_upgrade_relaunch_marker_path(temp_dir.path()).exists());
    assert_eq!(
        read_progress(temp_dir.path()).phase,
        UpgradePhase::Completed
    );
}

#[test]
fn healthy_wrong_version_backend_does_not_bypass_cli_upgrade_handoff() {
    let temp_dir = tempfile::tempdir().expect("temp dir");
    let port = spawn_one_shot_system_server(temp_dir.path(), 457, "0.0.162");
    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: super::super::current_time_millis(),
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(456),
        proxy_port: port,
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.163".to_string()),
        pending_install: None,
        rollback: None,
    };
    let state = test_backend_state(
        temp_dir.path().to_path_buf(),
        port,
        false,
        Some("previous handoff failed".to_string()),
    );
    *state.upgrade_relaunch.lock().expect("marker lock") = Some(marker);

    assert!(!clear_backend_unavailable_if_healthy(
        &state,
        "test observed wrong-version backend",
    ));
    assert!(!state.startup_ready.load(Ordering::SeqCst));
    assert!(state.startup_error.lock().expect("error lock").is_some());
}

#[test]
fn healthy_target_backend_on_another_port_does_not_complete_cli_upgrade_handoff() {
    use bifrost_core::upgrade_progress::{read_progress, UpgradePhase};

    let temp_dir = tempfile::tempdir().expect("temp dir");
    let active_port = spawn_one_shot_system_server(temp_dir.path(), 456, "0.0.163");
    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: super::super::current_time_millis(),
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(456),
        proxy_port: active_port.saturating_add(1),
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.163".to_string()),
        pending_install: None,
        rollback: None,
    };
    write_upgrade_relaunch_marker(temp_dir.path(), &marker).expect("write marker");
    let state = test_backend_state(
        temp_dir.path().to_path_buf(),
        active_port,
        false,
        Some("previous handoff failed".to_string()),
    );
    *state.upgrade_relaunch.lock().expect("marker lock") = Some(marker);

    assert!(!clear_backend_unavailable_if_healthy(
        &state,
        "test observed target backend on another port",
    ));
    assert!(desktop_upgrade_relaunch_marker_path(temp_dir.path()).exists());
    assert_ne!(
        read_progress(temp_dir.path()).phase,
        UpgradePhase::Completed
    );
}

#[test]
fn expired_cached_handoff_is_cleared_without_restarting_desktop() {
    let temp = tempfile::tempdir().unwrap();
    let state = test_backend_state(temp.path().to_path_buf(), 19900, false, None);
    let mut marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: 0,
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(456),
        proxy_port: 19901,
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.163".to_string()),
        pending_install: None,
        rollback: None,
    };
    write_upgrade_relaunch_marker(temp.path(), &marker).unwrap();
    *state.upgrade_relaunch.lock().unwrap() = Some(marker.clone());
    assert!(super::super::refresh_upgrade_relaunch(&state).is_none());
    assert!(state.upgrade_relaunch.lock().unwrap().is_none());
    assert!(!desktop_upgrade_relaunch_marker_path(temp.path()).exists());
    // Expiring an old cached marker must not remove a newer transaction.
    *state.upgrade_relaunch.lock().unwrap() = Some(marker.clone());
    marker.created_at_ms = super::super::current_time_millis();
    marker.proxy_port = 19902;
    write_upgrade_relaunch_marker(temp.path(), &marker).unwrap();
    let current = super::super::refresh_upgrade_relaunch(&state).unwrap();
    assert_eq!(current.proxy_port, 19902);
    assert_eq!(*state.port.lock().unwrap(), 19902);
    assert!(desktop_upgrade_relaunch_marker_path(temp.path()).exists());
}

#[test]
fn upgrade_relaunch_backend_pids_distinguish_desktop_owned_cli_owned_and_absent_cores() {
    let temp = tempfile::tempdir().expect("temp dir");
    let identity = BackendSystemIdentity {
        version: "0.0.208".to_string(),
        pid: 456,
        data_dir_fingerprint: Some(bifrost_storage::data_dir_fingerprint_for(temp.path())),
    };

    assert_eq!(
        resolve_upgrade_relaunch_backend_pids(temp.path(), 19900, Some(789), Some(&identity)),
        (Some(789), None),
        "a managed child handle is always desktop-owned"
    );

    fs::write(
        temp.path().join("runtime.json"),
        r#"{"pid":456,"port":19900,"runtime_start_mode":"desktop"}"#,
    )
    .expect("write desktop runtime marker");
    assert_eq!(
        resolve_upgrade_relaunch_backend_pids(temp.path(), 19900, None, Some(&identity)),
        (Some(456), None),
        "reused desktop-owned runtime without a child handle must stay desktop-owned"
    );

    fs::write(
        temp.path().join("runtime.json"),
        r#"{"pid":456,"port":19900,"runtime_start_mode":"daemon"}"#,
    )
    .expect("write daemon runtime marker");
    assert_eq!(
        resolve_upgrade_relaunch_backend_pids(temp.path(), 19900, None, Some(&identity)),
        (None, Some(456)),
        "live daemon runtime stays external CLI-owned"
    );

    let live_pid = std::process::id();
    fs::write(
        temp.path().join("runtime.json"),
        format!(r#"{{"pid":{live_pid},"port":19900,"runtime_start_mode":"daemon"}}"#),
    )
    .expect("write live daemon marker");
    assert_eq!(
        resolve_upgrade_relaunch_backend_pids(temp.path(), 19900, None, None),
        (None, Some(live_pid)),
        "live daemon recorded on port stays CLI-owned even during transient probe miss"
    );

    fs::remove_file(temp.path().join("runtime.json")).expect("remove runtime marker");
    assert_eq!(
        resolve_upgrade_relaunch_backend_pids(temp.path(), 19900, None, None),
        (Some(0), None),
        "when no core is running at all, relaunch must not fabricate a CLI-owned handoff"
    );
}

#[test]
fn manual_start_clears_cli_handoff_only_when_port_is_free_and_no_live_cli_exists() {
    let temp = tempfile::tempdir().expect("temp dir");
    let free_listener = TcpListener::bind((super::super::BACKEND_BIND_HOST, 0)).expect("bind");
    let free_port = free_listener.local_addr().expect("addr").port();
    drop(free_listener);

    let marker = DesktopUpgradeRelaunchMarker {
        schema_version: 1,
        created_at_ms: super::super::current_time_millis(),
        old_app_pid: 123,
        old_core_pid: None,
        observed_external_core_pid: Some(456),
        proxy_port: free_port,
        app_target: "/tmp/Bifrost.app".to_string(),
        target_version: Some("0.0.208".to_string()),
        pending_install: None,
        rollback: None,
    };

    assert!(manual_start_can_clear_cli_handoff(temp.path(), &marker));

    let (startup_port, startup_marker, startup_cleared) = resolve_backend_start_handoff(
        temp.path(),
        "startup",
        free_port.saturating_add(1),
        Some(marker.clone()),
    );
    assert!(!startup_cleared);
    assert_eq!(startup_port, free_port.saturating_add(1));
    assert_eq!(startup_marker, Some(marker.clone()));

    let (manual_port, manual_marker, manual_cleared) = resolve_backend_start_handoff(
        temp.path(),
        "frontend request",
        free_port.saturating_add(1),
        Some(marker.clone()),
    );
    assert!(manual_cleared);
    assert_eq!(manual_port, free_port);
    assert!(manual_marker.is_none());

    let live_pid = std::process::id();
    fs::write(
        temp.path().join("runtime.json"),
        format!(r#"{{"pid":{live_pid},"port":{free_port},"runtime_start_mode":"daemon"}}"#),
    )
    .expect("write live cli runtime");
    assert!(
        !manual_start_can_clear_cli_handoff(temp.path(), &marker),
        "manual start must not hijack a live CLI daemon recorded in runtime.json"
    );
    fs::write(
        temp.path().join("runtime.json"),
        format!(r#"{{"pid":0,"port":{free_port},"runtime_start_mode":"daemon"}}"#),
    )
    .expect("write malformed pid=0 runtime");
    assert!(
        manual_start_can_clear_cli_handoff(temp.path(), &marker),
        "malformed pid=0 runtime marker must not block manual start"
    );
    fs::remove_file(temp.path().join("runtime.json")).expect("remove runtime");

    let occupied = TcpListener::bind((super::super::BACKEND_BIND_HOST, 0)).expect("occupy port");
    let occupied_port = occupied.local_addr().expect("addr").port();
    let occupied_marker = DesktopUpgradeRelaunchMarker {
        proxy_port: occupied_port,
        ..marker.clone()
    };
    assert!(
        !manual_start_can_clear_cli_handoff(temp.path(), &occupied_marker),
        "manual start must not override while port is still occupied"
    );
    drop(occupied);

    let ready_port = spawn_one_shot_system_server(temp.path(), 777, "0.0.208");
    let ready_marker = DesktopUpgradeRelaunchMarker {
        proxy_port: ready_port,
        ..marker
    };
    assert!(
        !manual_start_can_clear_cli_handoff(temp.path(), &ready_marker),
        "manual start must reuse a ready target CLI backend instead of clearing handoff"
    );
}
