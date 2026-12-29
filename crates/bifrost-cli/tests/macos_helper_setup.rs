#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Duration;

use bifrost_automation::computer::helper_protocol::{
    CUA_HELPER_APP_NAME, CUA_HELPER_BUNDLE_ID, CUA_HELPER_PROTOCOL_VERSION,
};
use serde_json::{json, Value};

#[test]
fn setup_open_reuses_compatible_bundle_and_requests_only_missing_helper_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let app = data.join("helpers").join(CUA_HELPER_APP_NAME);
    let marker = app.join("Contents/Resources/tcc-sentinel");
    // Redirect only this child's LaunchServices invocation. No real TCC request
    // or change to a user's running helper is permitted during this test.
    let open = data.join("open");
    std::fs::write(
        &open,
        r#"#!/bin/sh
set -eu
test "$4" = "$BIFROST_DATA_DIR/helpers/Bifrost Computer Use.app"
test "$6" = "__cua-helper"
test "$8" = "$BIFROST_DATA_DIR"
test -e "$4/Contents/Resources/tcc-sentinel"
mkdir -p "$8/run"
mv "$8/fresh.json" "$8/run/cua-helper.json"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
    let child_data = data.to_owned();
    let setup = move |flag: &str| {
        let data = &child_data;
        let output = Command::new(env!("CARGO_BIN_EXE_bifrost"))
            .env("BIFROST_DATA_DIR", data)
            .env("APPLE_SIGNING_IDENTITY", "-")
            .env_remove("BIFROST_AUTOMATION_DRY_RUN_OPEN")
            .env("PATH", format!("{}:/usr/bin:/bin", data.display()))
            .args(["remote", "setup", flag, "--json"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let installed = setup("--install-helper");
    assert_eq!(installed["cua_helper"]["running"], false);
    std::fs::write(&marker, "preserve-cdhash").unwrap();
    // Repeated --install-helper on a protocol-compatible bundle must reuse it untouched.
    let repeat = setup("--install-helper");
    assert_eq!(repeat["cua_helper"]["installed"], true);
    assert!(marker.exists());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = json!({
        "port":listener.local_addr().unwrap().port(), "pid":std::process::id(),
        "token":"test-token", "bundle_id":CUA_HELPER_BUNDLE_ID,
        "protocol_version":CUA_HELPER_PROTOCOL_VERSION,
        "accessibility_trusted":true, "screen_recording_granted":false,
        "automation_permission":"granted",
    });
    std::fs::write(data.join("fresh.json"), endpoint.to_string()).unwrap();
    let worker = std::thread::spawn(move || setup("--open"));
    listener.set_nonblocking(true).unwrap();
    let mut requested = Vec::new();
    while !worker.is_finished() {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).unwrap() == 0 {
            continue;
        }
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["token"], endpoint["token"]);
        let result = match request["method"].as_str().unwrap() {
            "abort.poll" => json!({ "aborted": true }),
            "ping" => json!({
                "protocol_version":CUA_HELPER_PROTOCOL_VERSION,
                "accessibility_trusted":true, "screen_recording_granted":!requested.is_empty(),
                "automation_permission":"granted",
            }),
            "permissions.open" => {
                requested.push(request["params"]["permission_id"].clone());
                json!({})
            }
            other => panic!("unexpected method {other}"),
        };
        writeln!(stream, "{}", json!({"ok": true, "result":result})).unwrap();
    }
    let report = worker.join().unwrap();
    assert_eq!(requested, [json!("screen_recording")]);
    assert_eq!(report["permissions"]["computer_use_ready"], true);
    assert_eq!(report["abort"]["aborted"], true);
    assert!(
        marker.exists(),
        "--open must reuse compatible helper bundle without replacing or re-signing"
    );
    assert!(app.join("Contents/Resources/bifrost.icns").is_file());

    // Explicit --force-reinstall-helper replaces the bundle and removes the sentinel.
    let _ = std::fs::remove_file(data.join("run/cua-helper.json"));
    let forced_out = Command::new(env!("CARGO_BIN_EXE_bifrost"))
        .env("BIFROST_DATA_DIR", data)
        .env("APPLE_SIGNING_IDENTITY", "-")
        .env_remove("BIFROST_AUTOMATION_DRY_RUN_OPEN")
        .args(["remote", "setup", "--force-reinstall-helper", "--json"])
        .output()
        .unwrap();
    assert!(
        forced_out.status.success(),
        "{}",
        String::from_utf8_lossy(&forced_out.stderr)
    );
    assert!(
        !marker.exists(),
        "--force-reinstall-helper must replace the managed helper bundle"
    );
}
