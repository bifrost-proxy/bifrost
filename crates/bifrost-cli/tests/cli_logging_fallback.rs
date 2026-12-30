#![cfg(unix)]

use std::process::{Command, Output};

fn invoke(root: &std::path::Path, rust_log: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bifrost"));
    // A regular file as HOME makes its default log directory unavailable,
    // including when tests run as root.
    cmd.env("HOME", root.join("unavailable-home"))
        .env("BIFROST_REMOTE_DIR", root.join("remote"))
        .env_remove("BIFROST_DATA_DIR")
        .env("CI", "1")
        .env_remove("BIFROST_FORCE_UPDATE_CHECK")
        .args(args);
    match rust_log {
        Some(level) => {
            cmd.env("RUST_LOG", level);
        }
        None => {
            cmd.env_remove("RUST_LOG");
        }
    }
    cmd.output().unwrap()
}

#[test]
fn remote_default_falls_back_to_quiet_stderr_when_default_home_unavailable() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();

    let output = invoke(
        root.path(),
        None,
        &["remote", "--relay-url", "http://127.0.0.1:1", "job", "list"],
    );
    assert!(output.status.success(), "{:?}", output);
    assert!(root
        .path()
        .join("remote/remote-caller-identity.json")
        .is_file());
    assert!(root.path().join("remote/remote-device.key").is_file());
    assert!(!root.path().join("remote/logs").exists());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("logging initialized"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("logging initialized"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Failed to initialize logging"));
}

#[test]
fn remote_fallback_emits_stderr_diagnostics_when_rust_log_is_set() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();

    let output = invoke(
        root.path(),
        Some("info"),
        &["remote", "--relay-url", "http://127.0.0.1:1", "job", "list"],
    );
    assert!(output.status.success(), "{:?}", output);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("logging initialized"));
    assert!(String::from_utf8_lossy(&output.stderr)
        .contains("default log directory unavailable; logging initialized on stderr"));
}

#[test]
fn non_remote_commands_also_fall_back_to_stderr_when_default_home_unavailable() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();

    let quiet = invoke(root.path(), None, &["completions", "zsh"]);
    assert!(quiet.status.success(), "{:?}", quiet);
    assert!(String::from_utf8_lossy(&quiet.stdout).contains("#compdef bifrost"));
    assert!(quiet.stderr.is_empty(), "unexpected stderr: {:?}", quiet);

    let verbose = invoke(root.path(), Some("info"), &["completions", "zsh"]);
    assert!(verbose.status.success(), "{:?}", verbose);
    assert!(String::from_utf8_lossy(&verbose.stdout).contains("#compdef bifrost"));
    assert!(!String::from_utf8_lossy(&verbose.stdout).contains("logging initialized"));
    assert!(String::from_utf8_lossy(&verbose.stderr)
        .contains("default log directory unavailable; logging initialized on stderr"));
}

#[test]
fn explicit_file_logging_still_reports_an_unavailable_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();

    for args in [
        vec![
            "--log-output",
            "file",
            "remote",
            "--relay-url",
            "http://127.0.0.1:1",
            "job",
            "list",
        ],
        vec!["--log-output", "file", "completions", "zsh"],
    ] {
        let output = invoke(root.path(), Some("info"), &args);
        assert!(!output.status.success(), "expected failure for {:?}", args);
        assert!(String::from_utf8_lossy(&output.stderr).contains("Failed to initialize logging"));
    }
    assert!(!root.path().join("remote").exists());
}

#[test]
fn explicit_log_directory_keeps_file_logging_without_stderr_noise() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("unavailable-home"), "not a directory").unwrap();
    let logs = root.path().join("logs");

    let output = invoke(
        root.path(),
        Some("info"),
        &[
            "--log-dir",
            logs.to_str().unwrap(),
            "remote",
            "--relay-url",
            "http://127.0.0.1:1",
            "job",
            "list",
        ],
    );
    assert!(output.status.success(), "{:?}", output);
    assert!(std::fs::read_dir(logs).unwrap().next().is_some());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("logging initialized"));
}
