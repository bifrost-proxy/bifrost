use std::process::Command;

#[test]
fn helper_reports_startup_failure_without_starting_the_cli() {
    let blocked = tempfile::NamedTempFile::new().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_bifrost-cua-helper"))
        .env("BIFROST_DATA_DIR", blocked.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    #[cfg(target_os = "macos")]
    assert!(message.contains("NotADirectory"), "{message}");
    #[cfg(not(target_os = "macos"))]
    assert!(message.contains("requires macOS"), "{message}");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires an interactive macOS session and a release build"]
fn signed_helper_install_launch_and_upgrade() {
    use bifrost_automation::computer::helper_protocol::*;
    use std::{fs, path::Path, time::Duration};

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("isolated data");
    let contents = temp.path().join("Bifrost.app/Contents");
    let sidecar = contents.join("Resources/resources/bin/bifrost");
    fs::create_dir_all(sidecar.parent().unwrap()).unwrap();
    fs::write(&sidecar, b"must not be copied").unwrap();
    let helpers = contents.join("Helpers");
    let package = |source: &Path| {
        Command::new("bash")
            .arg("../../scripts/package-cua-helper-app.sh")
            .arg(source)
            .arg(&helpers)
            .env("APPLE_SIGNING_IDENTITY", "-")
            .status()
            .unwrap()
            .success()
    };
    assert!(!package(&sidecar));
    assert!(package(Path::new(env!("CARGO_BIN_EXE_bifrost-cua-helper"))));
    let bundled = helpers.join(CUA_HELPER_APP_NAME);
    assert_eq!(
        read_helper_bundle_protocol_version(&bundled),
        Some(CUA_HELPER_PROTOCOL_VERSION)
    );

    let installed = install_cua_helper_app(&data, &sidecar).unwrap();
    let managed = Path::new(&installed.app_path);
    let executable = managed
        .join("Contents/MacOS")
        .join(CUA_HELPER_EXECUTABLE_NAME);
    let before = fs::read(&executable).unwrap();
    assert!(before.len() < 16 * 1024 * 1024);
    for app in [&bundled, managed] {
        assert!(Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(app)
            .status()
            .unwrap()
            .success());
    }
    let status = launch_cua_helper_app(&data).unwrap();
    let client = CuaHelperClient::connect(&data).unwrap();
    let ping = client.ping();
    let upgrade = refresh_cua_helper_after_upgrade(&data, &sidecar);
    client.shutdown().unwrap();
    for _ in 0..100 {
        if !cua_helper_endpoint_path(&data).exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!cua_helper_endpoint_path(&data).exists());
    assert!(status.running);
    let ping = ping.unwrap();
    assert_eq!(ping["bundle_id"], CUA_HELPER_BUNDLE_ID);
    assert_eq!(ping["protocol_version"], CUA_HELPER_PROTOCOL_VERSION);
    assert!(ping["accessibility_trusted"].is_boolean());
    assert!(ping["screen_recording_granted"].is_boolean());
    assert!(ping["automation_permission"].is_string());
    assert!(matches!(
        upgrade.unwrap(),
        Some(CuaHelperUpgradeAction::Reused(_))
    ));
    assert_eq!(fs::read(executable).unwrap(), before);
}
