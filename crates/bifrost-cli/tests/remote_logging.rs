#![cfg(unix)]

use std::process::{Command, Output};

fn invoke(root: &std::path::Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bifrost"))
        // A regular file as HOME makes its default log directory unavailable,
        // including when tests run as root.
        .env("HOME", root.join("unavailable-home"))
        .env("BIFROST_REMOTE_DIR", root.join("remote"))
        .env_remove("BIFROST_DATA_DIR")
        .env("RUST_LOG", "info")
        .env("CI", "1")
        .env_remove("BIFROST_FORCE_UPDATE_CHECK")
        .args(extra)
        .args(["remote", "--relay-url", "http://127.0.0.1:1", "job", "list"])
        .output()
        .unwrap()
}

#[test]
fn remote_default_logs_to_stderr_without_touching_default_data_dir() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();
    let output = invoke(root.path(), &[]);
    assert!(output.status.success(), "{:?}", output);
    assert!(root
        .path()
        .join("remote/remote-caller-identity.json")
        .is_file());
    assert!(root.path().join("remote/remote-device.key").is_file());
    assert!(!root.path().join("remote/logs").exists());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("logging initialized"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("logging initialized on stderr"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Failed to initialize logging"));
}

#[test]
fn remote_explicit_file_logging_still_reports_an_unavailable_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();
    let output = invoke(root.path(), &["--log-output", "file"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Failed to initialize logging"));
    assert!(!root.path().join("remote").exists());
}

#[test]
fn remote_explicit_log_directory_keeps_file_logging() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();
    let logs = root.path().join("logs");
    let output = invoke(root.path(), &["--log-dir", logs.to_str().unwrap()]);
    assert!(output.status.success(), "{:?}", output);
    assert!(std::fs::read_dir(logs).unwrap().next().is_some());
}
