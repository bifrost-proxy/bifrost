use super::*;

#[test]
fn lifecycle_diagnostics_tolerate_unwritable_data_path() {
    const MARKER: &str = "BIFROST_PROCESS_DIAGNOSTICS_FAILURE_CHILD";
    if std::env::var_os(MARKER).is_none() {
        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .arg("--exact")
                .arg("process::tests::lifecycle_diagnostics_tolerate_unwritable_data_path")
                .arg("--nocapture")
                .env(MARKER, "1")
                .status()
                .expect("run isolated diagnostics failure test");
        assert!(status.success());
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let blocked = temp.path().join("not-a-directory");
    std::fs::write(&blocked, b"file").unwrap();
    std::env::set_var("BIFROST_DATA_DIR", &blocked);
    let info = RuntimeInfo::new(
        std::process::id(),
        9900,
        None,
        Some("127.0.0.1".into()),
        RuntimeStartMode::Daemon,
    );
    persist_runtime_lifecycle_diagnostics(&info);
}

#[test]
fn process_identity_classification_only_treats_esrch_as_definite_exit() {
    assert_eq!(
        classify_process_identity_from_probe(Err(404), 404, bifrost_core::StartTimeMatch::Unknown),
        ProcessIdentityStatus::Exited
    );
    assert_eq!(
        classify_process_identity_from_probe(Err(403), 404, bifrost_core::StartTimeMatch::Unknown),
        ProcessIdentityStatus::Unknown
    );
    assert_eq!(
        classify_process_identity_from_probe(
            Ok(()),
            404,
            bifrost_core::StartTimeMatch::Mismatch {
                recorded: 10,
                observed: 20
            }
        ),
        ProcessIdentityStatus::Reused
    );
    assert_eq!(
        classify_process_identity_from_probe(Ok(()), 404, bifrost_core::StartTimeMatch::Unknown),
        ProcessIdentityStatus::Alive
    );
}

#[test]
fn runtime_system_proxy_host_maps_wildcard_listeners_to_loopback() {
    assert_eq!(runtime_system_proxy_host(Some("0.0.0.0")), "127.0.0.1");
    assert_eq!(runtime_system_proxy_host(Some("[::]")), "127.0.0.1");
    assert_eq!(runtime_system_proxy_host(Some("::")), "127.0.0.1");
    assert_eq!(runtime_system_proxy_host(Some("")), "127.0.0.1");
    assert_eq!(runtime_system_proxy_host(None), "127.0.0.1");
    assert_eq!(
        runtime_system_proxy_host(Some("192.168.1.20")),
        "192.168.1.20"
    );
}

#[test]
fn admin_runtime_overview_requires_matching_port_pid_and_version() {
    let current_pid = std::process::id();
    let overview = AdminRuntimeOverview {
        server: AdminRuntimeServer { port: 18888 },
        system: AdminRuntimeSystem {
            pid: current_pid,
            uptime_secs: 12,
            version: "0.0.test".to_string(),
            data_dir_fingerprint: Some("same-data-dir".to_string()),
        },
    };

    let runtime =
        runtime_info_from_admin_overview(18888, overview, Some(current_pid), Some("same-data-dir"))
            .expect("matching Bifrost overview should be accepted");

    assert_eq!(runtime.pid, current_pid);
    assert_eq!(runtime.port, 18888);
    assert_eq!(runtime.host.as_deref(), Some("127.0.0.1"));
    assert_eq!(runtime.start_mode, RuntimeStartMode::Unknown);
    assert!(!runtime.restartable_runtime);
}

#[test]
fn recovered_runtime_preserves_matching_process_lifecycle_metadata() {
    let recorded = RuntimeInfo {
        pid: 42,
        port: 18888,
        socks5_port: Some(18889),
        host: Some("0.0.0.0".to_string()),
        started_at_ms: Some(100),
        start_mode: RuntimeStartMode::Desktop,
        restartable_runtime: false,
        binary_path: Some(PathBuf::from("/Applications/Bifrost.app/bifrost")),
        system_proxy_enabled: Some(true),
        system_proxy_config_revision: Some(42),
        system_proxy_bypass: Some("localhost".to_string()),
        health_port: Some(18890),
        listener_mode: None,
        launch: RuntimeLaunchMetadata {
            service_manager: Some(RuntimeServiceManager {
                kind: ServiceManagerKind::Systemd,
                unit: Some("bifrost.service".to_string()),
                user_scope: false,
            }),
            env_configured_listeners: vec!["BIFROST_HYSTERIA2_LISTEN".to_string()],
            access_mode: Some("whitelist".to_string()),
            whitelist: Some(vec!["10.3.0.3".to_string()]),
            super_performance_mode: Some(true),
            no_tray: Some(true),
        },
    };
    let discovered = RuntimeInfo {
        pid: 42,
        port: 18888,
        socks5_port: None,
        host: Some("127.0.0.1".to_string()),
        started_at_ms: Some(200),
        start_mode: RuntimeStartMode::Unknown,
        restartable_runtime: false,
        binary_path: None,
        system_proxy_enabled: None,
        system_proxy_config_revision: None,
        system_proxy_bypass: None,
        health_port: None,
        listener_mode: None,
        launch: RuntimeLaunchMetadata::default(),
    };

    let recovered = preserve_recorded_runtime_metadata(discovered, Some(&recorded));

    assert_eq!(recovered.pid, 42);
    assert_eq!(recovered.started_at_ms, Some(200));
    assert_eq!(recovered.start_mode, RuntimeStartMode::Desktop);
    assert_eq!(recovered.host.as_deref(), Some("0.0.0.0"));
    assert_eq!(recovered.socks5_port, Some(18889));
    assert_eq!(recovered.health_port, Some(18890));
    assert_eq!(recovered.system_proxy_enabled, Some(true));
    assert_eq!(recovered.system_proxy_config_revision, Some(42));
    assert_eq!(recovered.launch, recorded.launch);
}

#[test]
fn recovered_runtime_does_not_copy_metadata_from_another_port() {
    let recorded = RuntimeInfo::new(
        41,
        18889,
        None,
        Some("0.0.0.0".to_string()),
        RuntimeStartMode::Desktop,
    );
    let discovered = RuntimeInfo::new(
        42,
        18888,
        None,
        Some("127.0.0.1".to_string()),
        RuntimeStartMode::Unknown,
    );

    let recovered = preserve_recorded_runtime_metadata(discovered, Some(&recorded));

    assert_eq!(recovered.pid, 42);
    assert_eq!(recovered.start_mode, RuntimeStartMode::Unknown);
    assert_eq!(recovered.host.as_deref(), Some("127.0.0.1"));
}

#[test]
fn recovered_runtime_does_not_copy_metadata_from_replaced_process() {
    let recorded = RuntimeInfo::new(
        41,
        18888,
        None,
        Some("0.0.0.0".to_string()),
        RuntimeStartMode::Desktop,
    );
    let discovered = RuntimeInfo::new(
        42,
        18888,
        None,
        Some("127.0.0.1".to_string()),
        RuntimeStartMode::Unknown,
    );

    let recovered = preserve_recorded_runtime_metadata(discovered, Some(&recorded));

    assert_eq!(recovered.pid, 42);
    assert_eq!(recovered.start_mode, RuntimeStartMode::Unknown);
    assert_eq!(recovered.host.as_deref(), Some("127.0.0.1"));
}

#[test]
fn marker_cleanup_never_removes_another_runtime_owner() {
    let temp = tempfile::tempdir().expect("temporary marker directory");
    let pid_file = temp.path().join("bifrost.pid");
    let runtime_file = temp.path().join("runtime.json");
    let runtime = RuntimeInfo::new(
        222,
        18888,
        None,
        Some("127.0.0.1".to_string()),
        RuntimeStartMode::Daemon,
    );
    std::fs::write(&pid_file, "222").expect("write pid marker");
    std::fs::write(
        &runtime_file,
        serde_json::to_vec(&runtime).expect("serialize runtime marker"),
    )
    .expect("write runtime marker");

    assert!(!remove_runtime_markers_at(&pid_file, &runtime_file, 111)
        .expect("mismatched cleanup succeeds without mutation"));
    assert!(pid_file.exists());
    assert!(runtime_file.exists());

    assert!(remove_runtime_markers_at(&pid_file, &runtime_file, 222)
        .expect("matching cleanup succeeds"));
    assert!(!pid_file.exists());
    assert!(!runtime_file.exists());
}

#[test]
fn marker_cleanup_removes_only_the_matching_marker_during_handoff() {
    let temp = tempfile::tempdir().expect("temporary marker directory");
    let pid_file = temp.path().join("bifrost.pid");
    let runtime_file = temp.path().join("runtime.json");
    let replacement = RuntimeInfo::new(
        222,
        18888,
        None,
        Some("127.0.0.1".to_string()),
        RuntimeStartMode::Daemon,
    );
    std::fs::write(&pid_file, "111").expect("write stale pid marker");
    std::fs::write(
        &runtime_file,
        serde_json::to_vec(&replacement).expect("serialize replacement runtime marker"),
    )
    .expect("write replacement runtime marker");

    assert!(remove_runtime_markers_at(&pid_file, &runtime_file, 111)
        .expect("stale owner cleanup succeeds"));
    assert!(!pid_file.exists());
    assert!(runtime_file.exists());
    assert_eq!(
        serde_json::from_slice::<RuntimeInfo>(
            &std::fs::read(&runtime_file).expect("read replacement runtime marker")
        )
        .expect("parse replacement runtime marker")
        .pid,
        222
    );
}

#[test]
fn admin_runtime_overview_rejects_listener_pid_mismatch() {
    let current_pid = std::process::id();
    let overview = AdminRuntimeOverview {
        server: AdminRuntimeServer { port: 18888 },
        system: AdminRuntimeSystem {
            pid: current_pid,
            uptime_secs: 12,
            version: "0.0.test".to_string(),
            data_dir_fingerprint: Some("same-data-dir".to_string()),
        },
    };

    assert!(runtime_info_from_admin_overview(
        18888,
        overview,
        Some(current_pid.saturating_add(1)),
        Some("same-data-dir")
    )
    .is_none());
}

#[test]
fn admin_runtime_overview_rejects_wrong_port_or_empty_version() {
    let current_pid = std::process::id();
    let wrong_port = AdminRuntimeOverview {
        server: AdminRuntimeServer { port: 18889 },
        system: AdminRuntimeSystem {
            pid: current_pid,
            uptime_secs: 12,
            version: "0.0.test".to_string(),
            data_dir_fingerprint: Some("same-data-dir".to_string()),
        },
    };
    assert!(
        runtime_info_from_admin_overview(18888, wrong_port, None, Some("same-data-dir")).is_none()
    );

    let empty_version = AdminRuntimeOverview {
        server: AdminRuntimeServer { port: 18888 },
        system: AdminRuntimeSystem {
            pid: current_pid,
            uptime_secs: 12,
            version: " ".to_string(),
            data_dir_fingerprint: Some("same-data-dir".to_string()),
        },
    };
    assert!(
        runtime_info_from_admin_overview(18888, empty_version, None, Some("same-data-dir"))
            .is_none()
    );

    let zero_pid = AdminRuntimeOverview {
        server: AdminRuntimeServer { port: 18888 },
        system: AdminRuntimeSystem {
            pid: 0,
            uptime_secs: 12,
            version: "0.0.test".to_string(),
            data_dir_fingerprint: Some("same-data-dir".to_string()),
        },
    };
    assert!(
        runtime_info_from_admin_overview(18888, zero_pid, None, Some("same-data-dir")).is_none()
    );

    let foreign = AdminRuntimeOverview {
        server: AdminRuntimeServer { port: 18888 },
        system: AdminRuntimeSystem {
            pid: current_pid,
            uptime_secs: 12,
            version: "0.0.test".to_string(),
            data_dir_fingerprint: Some("foreign-data-dir".to_string()),
        },
    };
    assert!(
        runtime_info_from_admin_overview(18888, foreign, None, Some("same-data-dir")).is_none()
    );
}

#[test]
fn discover_bifrost_runtime_reads_live_admin_overview() {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let pid = std::process::id();
    let data_dir_fingerprint = bifrost_storage::data_dir_fingerprint();
    let server = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().expect("accept overview request");
            let mut request = [0_u8; 2048];
            let read = stream.read(&mut request).expect("read overview request");
            let request = String::from_utf8_lossy(&request[..read]);
            assert!(request.starts_with("GET /_bifrost/api/system/overview "));

            let body = format!(
                r#"{{"server":{{"port":{port}}},"system":{{"pid":{pid},"uptime_secs":12,"version":"0.0.test","data_dir_fingerprint":"{data_dir_fingerprint}"}}}}"#
            );
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("write overview response");
        }
    });

    let runtime = discover_bifrost_runtime(port).expect("discover live overview");
    assert!(discover_runtime_version(port, Some("0.0.stale")).is_none());
    assert_eq!(
        discover_runtime_version(port, Some("v0.0.test"))
            .unwrap()
            .pid,
        pid
    );
    server.join().expect("overview server");

    assert_eq!(runtime.pid, pid);
    assert_eq!(runtime.port, port);
    assert_eq!(runtime.host.as_deref(), Some("127.0.0.1"));
}

#[test]
fn recover_bifrost_runtime_repairs_missing_markers() {
    const MARKER: &str = "BIFROST_RUNTIME_RECOVERY_CHILD";
    if std::env::var_os(MARKER).is_none() {
        let temp = tempfile::tempdir().expect("temporary Bifrost data directory");
        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .arg("--exact")
                .arg("process::tests::recover_bifrost_runtime_repairs_missing_markers")
                .arg("--nocapture")
                .env(MARKER, "1")
                .env("BIFROST_DATA_DIR", temp.path())
                .status()
                .expect("run isolated runtime recovery test");
        assert!(status.success());
        return;
    }

    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let pid = std::process::id();
    let data_dir_fingerprint = bifrost_storage::data_dir_fingerprint();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept recovery request");
        let mut request = [0_u8; 2048];
        let read = stream.read(&mut request).expect("read recovery request");
        let request = String::from_utf8_lossy(&request[..read]);
        assert!(request.starts_with("GET /_bifrost/api/system/overview "));
        let body = format!(
            r#"{{"server":{{"port":{port}}},"system":{{"pid":{pid},"uptime_secs":1,"version":"0.0.test","data_dir_fingerprint":"{data_dir_fingerprint}"}}}}"#
        );
        write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("write recovery response");
    });

    let recovered = recover_bifrost_runtime(port).expect("recover live runtime");
    server.join().expect("recovery server");

    assert_eq!(recovered.pid, pid);
    assert_eq!(read_pid(), Some(pid));
    assert_eq!(read_runtime_info().map(|runtime| runtime.port), Some(port));
}

#[test]
fn test_find_process_on_port_returns_some_for_listening_port() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    // macOS can take a short moment to expose a newly bound listener to
    // lsof, especially while the full workspace suite is spawning many
    // child processes. Poll within a small bound instead of assuming the
    // first process-table snapshot is immediately consistent.
    let result = (0..20).find_map(|_| {
        let result = find_process_on_port(port);
        if result.is_none() {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        result
    });
    assert!(
        result.is_some(),
        "should find the current process listening on port {}",
        port
    );

    let info = result.unwrap();
    assert_eq!(info.pid, std::process::id());
    assert!(!info.name.is_empty());

    drop(listener);
}

#[test]
fn test_find_process_on_port_returns_none_for_free_port() {
    // Port zero asks the OS to allocate a real ephemeral port when binding;
    // it is never itself a listening port. Avoid releasing an ephemeral
    // port and racing another parallel test or process that can immediately
    // claim the same number before lsof/netstat runs.
    let result = find_process_on_port(0);
    assert!(
        result.is_none(),
        "should not find any process listening on reserved port zero"
    );
}

#[cfg(any(unix, windows))]
#[test]
fn wait_for_port_released_returns_quickly_when_port_is_free() {
    let mut attempts = Vec::new();
    for _ in 0..10 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let start = std::time::Instant::now();
        let freed = wait_for_port_released(port, std::time::Duration::from_secs(2));
        let elapsed = start.elapsed();
        attempts.push((port, freed, elapsed));
        if freed {
            assert!(
                elapsed < std::time::Duration::from_millis(1500),
                "free port should return well before the 2s timeout; took {:?}",
                elapsed
            );
            return;
        }
    }
    panic!("expected one free ephemeral port to be reported free; attempts={attempts:?}");
}

#[cfg(any(unix, windows))]
#[test]
fn wait_for_port_released_times_out_when_port_is_held() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let start = std::time::Instant::now();
    let freed = wait_for_port_released(port, std::time::Duration::from_millis(400));
    let elapsed = start.elapsed();
    drop(listener);

    assert!(!freed, "held port {} should NOT be reported free", port);
    assert!(
        elapsed >= std::time::Duration::from_millis(350),
        "probe should use most of the budget; took {:?}",
        elapsed
    );
}

#[cfg(any(unix, windows))]
#[test]
fn wait_for_port_released_times_out_when_udp_port_is_held() {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();

    let start = std::time::Instant::now();
    let freed = wait_for_port_released(port, std::time::Duration::from_millis(400));
    let elapsed = start.elapsed();
    drop(socket);

    assert!(!freed, "held UDP port {} should NOT be reported free", port);
    assert!(
        elapsed >= std::time::Duration::from_millis(350),
        "probe should use most of the budget; took {:?}",
        elapsed
    );
}

#[test]
fn runtime_info_defaults_old_json_to_not_restartable() {
    let json = r#"{
          "pid": 42,
          "port": 9900,
          "host": "127.0.0.1"
        }"#;

    let info: RuntimeInfo = serde_json::from_str(json).expect("old runtime json parses");

    assert_eq!(info.start_mode, RuntimeStartMode::Unknown);
    assert!(!info.restartable_runtime);
    assert!(!info.restartable_daemon());
}

#[test]
fn runtime_info_accepts_legacy_start_mode_alias() {
    let json = r#"{
          "pid": 42,
          "port": 9900,
          "start_mode": "daemon",
          "restartable_runtime": true,
          "binary_path": "/tmp/bifrost"
        }"#;

    let info: RuntimeInfo = serde_json::from_str(json).expect("legacy runtime json parses");

    assert_eq!(info.start_mode, RuntimeStartMode::Daemon);
    assert!(info.restartable_daemon());
    assert_eq!(info.binary_path, Some(PathBuf::from("/tmp/bifrost")));
}

#[test]
fn runtime_info_new_daemon_is_restartable() {
    let info = RuntimeInfo::new(
        42,
        9900,
        None,
        Some("127.0.0.1".to_string()),
        RuntimeStartMode::Daemon,
    );

    assert!(info.restartable_runtime);
    assert!(info.restartable_daemon());
    assert_eq!(info.start_mode, RuntimeStartMode::Daemon);

    let json = serde_json::to_value(&info).expect("runtime info serializes");
    assert_eq!(json["runtime_start_mode"], "daemon");
    assert!(json.get("start_mode").is_none());
}

#[test]
fn runtime_info_new_desktop_is_app_bound_not_cli_restartable() {
    let info = RuntimeInfo::new(
        42,
        9900,
        None,
        Some("127.0.0.1".to_string()),
        RuntimeStartMode::Desktop,
    );

    assert!(!info.restartable_runtime);
    assert!(!info.restartable_daemon());
    assert_eq!(info.start_mode, RuntimeStartMode::Desktop);

    let json = serde_json::to_value(&info).expect("runtime info serializes");
    assert_eq!(json["runtime_start_mode"], "desktop");
}
