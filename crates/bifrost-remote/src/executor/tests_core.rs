use super::shell_policy::*;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use bifrost_storage::{RemoteShellPolicy, RemoteShellSet, RemoteShellStore};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn path_is_within_rejects_dotdot_traversal() {
    // P1-6: `..` must not let a cwd escape the allowlisted prefix.
    assert!(!path_is_within("/allowed/../etc", "/allowed"));
    assert!(!path_is_within("/allowed/sub/../../etc", "/allowed"));
    // Legitimate subpaths and the prefix itself stay allowed.
    assert!(path_is_within("/allowed/sub", "/allowed"));
    assert!(path_is_within("/allowed", "/allowed"));
    assert!(path_is_within("/allowed/sub/../sub2", "/allowed"));
    // A sibling that merely shares a string prefix is not within.
    assert!(!path_is_within("/allowedother", "/allowed"));
}

#[test]
fn shell_policy_metadata_parses_pr7_fields() {
    let json = serde_json::json!({
        "max_wall_clock_ms": 7_200_000u64,
        "max_output_bytes_total": 1_073_741_824u64,
        "allow_resume": true
    });
    let meta: ShellPolicyMetadata =
        serde_json::from_value(json).expect("parse PR#7 policy metadata");
    assert_eq!(meta.max_wall_clock_ms, Some(7_200_000));
    assert_eq!(meta.max_output_bytes_total, Some(1_073_741_824));
    assert_eq!(meta.allow_resume, Some(true));
}

#[test]
fn shell_policy_metadata_defaults_pr7_fields_to_none() {
    let json = serde_json::json!({});
    let meta: ShellPolicyMetadata = serde_json::from_value(json).expect("parse empty metadata");
    assert!(meta.max_wall_clock_ms.is_none());
    assert!(meta.max_output_bytes_total.is_none());
    assert!(meta.allow_resume.is_none());
}

pub(super) fn setup_remote_shell_store() -> (std::sync::MutexGuard<'static, ()>, TempDir) {
    let guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    let store = RemoteShellStore::new().expect("remote shell store");
    let mut metadata = serde_json::json!({
        "exec_mode": "shell_text",
        "allowed_shell_patterns": ["^(?s:.*)$"],
        "max_timeout_ms": 5000
    });
    if let Some(shell) = simple_shell_program() {
        metadata["shell"] = serde_json::json!(shell);
    }
    store
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![RemoteShellPolicy {
                id: "test-shell".to_string(),
                name: "test-shell".to_string(),
                description: None,
                enabled: true,
                profile_id: None,
                metadata,
            }],
            profiles: vec![],
        })
        .expect("save remote shell store");
    (guard, dir)
}

pub(super) fn simple_shell_command() -> (&'static str, &'static str) {
    if cfg!(target_os = "windows") {
        ("[Console]::Write('hello')", "hello")
    } else {
        ("printf hello", "hello")
    }
}

pub(super) fn simple_shell_program() -> Option<&'static str> {
    if cfg!(target_os = "windows") {
        Some(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
    } else {
        None
    }
}

pub(super) fn stdin_shell_command() -> &'static str {
    if cfg!(target_os = "windows") {
        "[Console]::Out.WriteLine([Console]::In.ReadLine())"
    } else {
        "python3 -u -c 'import sys; print(sys.stdin.readline().strip())'"
    }
}

#[cfg(not(windows))]
pub(super) fn streaming_shell_command() -> (String, [&'static str; 2]) {
    if cfg!(target_os = "windows") {
        (
            "[Console]::Out.Write('first'); [Console]::Out.Flush(); Start-Sleep -Milliseconds 350; [Console]::Out.Write('second'); [Console]::Out.Flush()".to_string(),
            ["first", "second"],
        )
    } else {
        (
            "printf first; sleep 0.35; printf second".to_string(),
            ["first", "second"],
        )
    }
}

pub(super) fn idle_sleep_command() -> &'static str {
    if cfg!(target_os = "windows") {
        "Start-Sleep -Seconds 5"
    } else {
        "sleep 5"
    }
}

pub(super) fn wall_clock_output_command() -> &'static str {
    if cfg!(target_os = "windows") {
        "for ($i = 0; $i -lt 200; $i++) { [Console]::Write('.'); Start-Sleep -Milliseconds 50 }"
    } else {
        "i=0; while [ $i -lt 200 ]; do printf .; sleep 0.05; i=$((i+1)); done"
    }
}

pub(super) fn shell_timeout_test_completion_budget() -> Duration {
    // Windows process-tree teardown on a loaded CI host can take a couple
    // of seconds after the Tokio timeout has fired. Keep the behavioral
    // assertion strict on Unix while allowing for that platform cleanup
    // cost; the error assertion below still proves the timeout fired.
    if cfg!(target_os = "windows") {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(2)
    }
}

pub(super) fn current_dir_argv() -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            "Get-Location".to_string(),
        ]
    } else {
        vec!["/bin/pwd".to_string()]
    }
}

pub(super) fn repeated_pattern_command(repetitions: usize) -> String {
    let pattern = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    if cfg!(target_os = "windows") {
        format!("for ($i = 0; $i -lt {repetitions}; $i++) {{ [Console]::Write('{pattern}') }}")
    } else {
        format!("i=0; while [ $i -lt {repetitions} ]; do printf '{pattern}'; i=$((i+1)); done")
    }
}

pub(super) fn streaming_shell_program() -> &'static str {
    if cfg!(target_os = "windows") {
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    } else {
        "/bin/sh"
    }
}

#[test]
fn test_sha1_hex_known_value() {
    let digest = sha1_hex("hello");
    assert_eq!(digest, "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d");
}

#[test]
fn test_sha1_hex_empty() {
    let digest = sha1_hex("");
    assert_eq!(digest, "da39a3ee5e6b4b0d3255bfef95601890afd80709");
}

#[test]
fn test_validate_args_id_alphanumeric_with_hyphens() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "traffic.get".to_string(),
        args_json: Some(r#"{"id":"REQ-69e304e7-000033"}"#.to_string()),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_ok());
    assert_eq!(args.unwrap().id.as_deref(), Some("REQ-69e304e7-000033"));
}

#[test]
fn test_validate_args_id_rejects_special_chars() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "traffic.get".to_string(),
        args_json: Some(r#"{"id":"abc;DROP"}"#.to_string()),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_err());
}

#[test]
fn test_validate_args_id_rejects_too_long() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let long_id = "1".repeat(21);
    let cmd = RemoteCommand {
        command: "traffic.get".to_string(),
        args_json: Some(format!(r#"{{"id":"{}"}}"#, long_id)),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_err());
}

#[test]
fn test_validate_args_query_valid_chars() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "traffic.search".to_string(),
        args_json: Some(r#"{"query":"example.com/api-v2:443"}"#.to_string()),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_ok());
    assert_eq!(
        args.unwrap().query.as_deref(),
        Some("example.com/api-v2:443")
    );
}

#[test]
fn test_validate_args_query_rejects_control_chars() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "traffic.search".to_string(),
        args_json: Some(r#"{"query":"hello\u0000world"}"#.to_string()),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_err());
}

#[test]
fn test_validate_args_query_accepts_chinese() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "traffic.search".to_string(),
        args_json: Some(r#"{"query":"测试中文搜索"}"#.to_string()),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_ok());
    assert_eq!(args.unwrap().query.as_deref(), Some("测试中文搜索"));
}

#[test]
fn test_validate_args_query_accepts_special_url_chars() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "traffic.search".to_string(),
        args_json: Some(r#"{"query":"example.com/path?key=value&foo=bar"}"#.to_string()),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_ok());
}

#[test]
fn test_validate_args_query_rejects_too_long() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let long_query = "a".repeat(501);
    let cmd = RemoteCommand {
        command: "traffic.search".to_string(),
        args_json: Some(format!(r#"{{"query":"{}"}}"#, long_query)),
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_err());
}

#[test]
fn test_validate_args_search_keeps_legacy_limit_compatibility() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "search.get".to_string(),
        args_json: Some(r#"{"query":"hello","limit":5}"#.to_string()),
        ..Default::default()
    };
    let args = executor
        .parse_and_validate_args(&cmd)
        .expect("args should parse");
    assert_eq!(args.query.as_deref(), Some("hello"));
    assert_eq!(args.limit, Some(5));
}

#[test]
fn test_validate_args_no_args() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "status".to_string(),
        args_json: None,
        ..Default::default()
    };
    let args = executor.parse_and_validate_args(&cmd);
    assert!(args.is_ok());
}

#[tokio::test]
async fn test_execute_rejects_unknown_command() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "rm -rf".to_string(),
        args_json: None,
        ..Default::default()
    };
    let resp = executor.execute(&cmd).await.unwrap();
    assert_eq!(resp.exit_code, -1);
    assert!(resp.stderr.unwrap().contains("not allowed"));
}

#[tokio::test]
async fn test_execute_rejects_legacy_query_command_at_allowlist_boundary() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        command: "traffic.search".to_string(),
        args_json: Some(r#"{"query":"example.com"}"#.to_string()),
        ..Default::default()
    };

    let resp = executor
        .execute(&cmd)
        .await
        .expect("legacy command response");
    assert_eq!(resp.exit_code, -1);
    assert_eq!(
        resp.stderr.as_deref(),
        Some("Config error: command 'traffic.search' is not allowed")
    );
}

#[tokio::test]
async fn test_execute_rejects_mutating_query_declared_as_readonly() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        query: Some(CanonicalQueryCommand::TrafficClear(
            bifrost_command::TrafficClearArgs {
                ids: Some(vec!["REQ-1".to_string()]),
            },
        )),
        ..Default::default()
    };

    let resp = executor
        .execute(&cmd)
        .await
        .expect("traffic clear response");
    assert_eq!(resp.exit_code, -1);
    assert_eq!(
        resp.stderr.as_deref(),
        Some("Config error: mutating query 'traffic.clear' cannot be sent as query.readonly")
    );
}

#[test]
fn test_execute_shell_exec_shell_text() {
    let (_guard, _data_dir) = setup_remote_shell_store();
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        policy_id: Some("test-shell".to_string()),
        exec_mode: Some(ShellExecMode::ShellText),
        command_text: Some(simple_shell_command().0.to_string()),
        ..Default::default()
    };

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let resp = runtime
        .block_on(executor.execute(&cmd))
        .expect("shell exec response");
    assert_eq!(resp.exit_code, 0);
    assert_eq!(resp.stdout.as_deref(), Some(simple_shell_command().1));
}

#[test]
fn test_execute_shell_exec_forwards_stdin_stream() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    let mut metadata = serde_json::json!({
        "exec_mode": "shell_text",
        "allowed_shell_patterns": ["^(?s:.*)$"],
        "stdin_allowed": true,
        "max_timeout_ms": 60000
    });
    if let Some(shell) = simple_shell_program() {
        metadata["shell"] = serde_json::json!(shell);
    }
    RemoteShellStore::new()
        .expect("store")
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![RemoteShellPolicy {
                id: "stdin-shell".to_string(),
                name: "stdin-shell".to_string(),
                description: None,
                enabled: true,
                profile_id: None,
                metadata,
            }],
            profiles: vec![],
        })
        .expect("save");

    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        policy_id: Some("stdin-shell".to_string()),
        exec_mode: Some(ShellExecMode::ShellText),
        command_text: Some(stdin_shell_command().to_string()),
        stdin_mode: Some(crate::types::StdinMode::Stream),
        ..Default::default()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let resp = runtime
        .block_on(async {
            let task = tokio::spawn(async move {
                tx.send(b"hello remote stdin\n".to_vec())
                    .await
                    .expect("send stdin");
            });
            let resp = executor
                .execute_with_stdout_sink(&cmd, Some(rx), |_| async { Ok(()) })
                .await;
            task.await.expect("stdin task");
            resp
        })
        .expect("shell exec response");
    assert_eq!(resp.exit_code, 0);
    assert_eq!(
        resp.stdout
            .as_deref()
            .map(|stdout| stdout.replace("\r\n", "\n")),
        Some("hello remote stdin\n".to_string())
    );
}

#[cfg(unix)]
#[test]
fn test_execute_shell_exec_pty_reports_isatty_true() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    RemoteShellStore::new()
        .expect("store")
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![RemoteShellPolicy {
                id: "pty-shell".to_string(),
                name: "pty-shell".to_string(),
                description: None,
                enabled: true,
                profile_id: None,
                metadata: serde_json::json!({
                    "exec_mode": "shell_text",
                    "allowed_shell_patterns": ["^(?s:.*)$"],
                    "stdin_allowed": true,
                    "interactive_allowed": true,
                    "max_timeout_ms": 15000
                }),
            }],
            profiles: vec![],
        })
        .expect("save");

    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        policy_id: Some("pty-shell".to_string()),
        exec_mode: Some(ShellExecMode::ShellText),
        command_text: Some(
            "python3 -c 'import os,sys; print(os.isatty(0), os.isatty(1))'".to_string(),
        ),
        stdin_mode: Some(crate::types::StdinMode::Stream),
        pty: Some(crate::types::RemotePtyRequest {
            enabled: true,
            rows: Some(24),
            cols: Some(80),
        }),
        output_mode: Some(crate::types::OutputMode::PtyMerged),
        ..Default::default()
    };
    let (_tx, rx) = tokio::sync::mpsc::channel(4);
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let resp = runtime
        .block_on(executor.execute_with_stdout_sink(&cmd, Some(rx), |_| async { Ok(()) }))
        .expect("pty shell exec response");
    assert_eq!(resp.exit_code, 0);
    assert!(
        resp.stdout
            .as_deref()
            .unwrap_or_default()
            .contains("True True"),
        "expected PTY stdin/stdout to both report isatty true, got {:?}",
        resp.stdout
    );
}

#[cfg(windows)]
#[test]
fn test_windows_shell_detection_uses_powershell_command_flag_for_paths() {
    assert!(windows_shell_uses_command_flag("powershell"));
    assert!(windows_shell_uses_command_flag("pwsh.exe"));
    assert!(windows_shell_uses_command_flag(
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    ));
    assert!(!windows_shell_uses_command_flag("cmd.exe"));
}

#[cfg(windows)]
#[test]
fn test_windows_shell_detection_uses_login_flag_for_posix_shells() {
    assert!(windows_shell_uses_login_flag("bash"));
    assert!(windows_shell_uses_login_flag(
        r"C:\Program Files\Git\bin\bash.exe"
    ));
    assert!(!windows_shell_uses_login_flag("powershell.exe"));
    assert!(!windows_shell_uses_login_flag("cmd.exe"));
}

#[cfg(not(windows))]
#[test]
fn test_execute_shell_exec_streams_stdout_before_exit() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    let (shell_text, expected_chunks) = streaming_shell_command();
    RemoteShellStore::new()
        .expect("store")
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![RemoteShellPolicy {
                id: "stream-test".to_string(),
                name: "stream-test".to_string(),
                description: None,
                enabled: true,
                profile_id: None,
                metadata: serde_json::json!({
                    "exec_mode": "shell_text",
                    "allowed_shell_patterns": ["^(?s:.*)$"],
                    "shell": streaming_shell_program(),
                    "max_timeout_ms": 15000
                }),
            }],
            profiles: vec![],
        })
        .expect("save");

    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        policy_id: Some("stream-test".to_string()),
        exec_mode: Some(ShellExecMode::ShellText),
        command_text: Some(shell_text.to_string()),
        ..Default::default()
    };

    #[allow(clippy::type_complexity)]
    let received_at: Arc<Mutex<Vec<(Vec<u8>, Duration)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&received_at);
    let started = Instant::now();
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let resp = runtime
        .block_on(executor.execute_with_stdout_sink(&cmd, None, |chunk| {
            let sink = Arc::clone(&sink);
            let elapsed = started.elapsed();
            async move {
                sink.lock().expect("sink lock").push((chunk, elapsed));
                Ok(())
            }
        }))
        .expect("streaming shell exec response");

    assert_eq!(resp.exit_code, 0);
    assert_eq!(resp.stdout.as_deref(), Some("firstsecond"));
    let received = received_at.lock().expect("received lock");
    assert!(
        received.len() >= 2,
        "expected multiple streamed chunks, got {:?}",
        *received
    );
    assert_eq!(received[0].0.as_slice(), expected_chunks[0].as_bytes());
    assert_eq!(received[1].0.as_slice(), expected_chunks[1].as_bytes());
    assert!(
        received[0].1 < received[1].1,
        "first chunk should arrive before the delayed second chunk, got first={:?}, second={:?}",
        received[0].1,
        received[1].1
    );
    assert!(
        received[1].1 >= Duration::from_millis(250),
        "second chunk should arrive after the intentional delay, got {:?}",
        received[1].1
    );
}

#[test]
fn test_execute_shell_exec_rejects_unimplemented_sandbox_policy() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    let store = RemoteShellStore::new().expect("remote shell store");
    store
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![RemoteShellPolicy {
                id: "default-sandbox".to_string(),
                name: "Default Sandbox".to_string(),
                description: None,
                enabled: true,
                profile_id: None,
                metadata: serde_json::json!({
                    "exec_mode": "shell_text",
                    "allowed_shell_patterns": ["^(?s:.*)$"],
                    "reject_reason": "sandbox execution is not implemented yet on this target; choose Full Access or Custom Policies"
                }),
            }],
            profiles: vec![],
        })
        .expect("save remote shell store");
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let cmd = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        policy_id: Some("default-sandbox".to_string()),
        exec_mode: Some(ShellExecMode::ShellText),
        command_text: Some("printf hello".to_string()),
        ..Default::default()
    };

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let error = runtime
        .block_on(executor.execute(&cmd))
        .expect_err("shell exec should reject");
    assert_eq!(
        error.to_string(),
        "Config error: policy 'default-sandbox' is not executable: sandbox execution is not implemented yet on this target; choose Full Access or Custom Policies"
    );
}

#[test]
fn test_select_policy_id_for_command_rejects_ambiguous_target_match() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    RemoteShellStore::new()
        .expect("store")
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![
                RemoteShellPolicy {
                    id: "full-a".to_string(),
                    name: "full-a".to_string(),
                    description: None,
                    enabled: true,
                    profile_id: None,
                    metadata: serde_json::json!({
                        "exec_mode": "shell_text",
                        "allowed_shell_patterns": ["^(?s:.*)$"]
                    }),
                },
                RemoteShellPolicy {
                    id: "full-b".to_string(),
                    name: "full-b".to_string(),
                    description: None,
                    enabled: true,
                    profile_id: None,
                    metadata: serde_json::json!({
                        "exec_mode": "shell_text",
                        "allowed_shell_patterns": ["^(?s:.*)$"]
                    }),
                },
            ],
            profiles: vec![],
        })
        .expect("save remote shell store");

    let executor = RemoteInvokeExecutor::new("127.0.0.1", 8800);
    let command = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        exec_mode: Some(ShellExecMode::ShellText),
        command_text: Some("printf hello".to_string()),
        ..Default::default()
    };

    let error = executor
        .select_policy_id_for_command(&command, Some(&serde_json::json!({ "mode": "all" })))
        .expect_err("ambiguous match should fail");
    assert!(error.to_string().contains("matched multiple policies"));
}

#[tokio::test]
async fn test_resolve_traffic_id_accepts_numeric_sequence() {
    let (_server, host, port) = spawn_mock_http_server(vec![MockResponse {
        path_contains: "/_bifrost/api/traffic?limit=1&cursor=567&direction=backward",
        body_contains: None,
        content_type: "application/json".to_string(),
        body: serde_json::json!({
            "records": [{
                "id": "REQ-69e304e7-000566",
                "seq": 566,
                "m": "GET",
                "h": "example.com",
                "p": "/nextoncall",
                "s": 200,
                "res_sz": 128,
                "dur": 12,
                "proto": "https"
            }],
            "server_sequence": 566
        })
        .to_string(),
    }])
    .await;

    let executor = RemoteInvokeExecutor::new(&host, port);
    let resolved = executor.resolve_traffic_id("566").await.unwrap();
    assert_eq!(resolved, "REQ-69e304e7-000566");
}

#[tokio::test]
async fn test_list_traffic_forwards_all_supported_query_params() {
    let (_server, host, port) = spawn_mock_http_server(vec![MockResponse {
        path_contains: "/_bifrost/api/traffic?limit=7&cursor=123&direction=forward&method=POST&status=201&status_min=200&status_max=299&protocol=https&host_contains=api.example.com&url_contains=%2Fv1%2Fchat&path_contains=%2Fv1&content_type=application%2Fjson&client_ip=127.0.0.1&client_app=curl&has_rule_hit=true&is_websocket=false&is_sse=true&is_tunnel=false",
        body_contains: None,
        content_type: "application/json".to_string(),
        body: r#"{"records":[],"server_sequence":0}"#.to_string(),
    }])
    .await;

    let executor = RemoteInvokeExecutor::new(&host, port);
    let args = CommandArgs {
        limit: Some(7),
        cursor: Some(123),
        direction: Some("forward".to_string()),
        method: Some("POST".to_string()),
        status: Some(201),
        status_min: Some(200),
        status_max: Some(299),
        protocol: Some("https".to_string()),
        host: Some("api.example.com".to_string()),
        url: Some("/v1/chat".to_string()),
        path: Some("/v1".to_string()),
        content_type: Some("application/json".to_string()),
        client_ip: Some("127.0.0.1".to_string()),
        client_app: Some("curl".to_string()),
        has_rule_hit: Some(true),
        is_websocket: Some(false),
        is_sse: Some(true),
        is_tunnel: Some(false),
        ..Default::default()
    };

    let body = executor.list_traffic(&args).await.unwrap();
    assert!(body.contains("\"records\":[]"));
}

#[tokio::test]
async fn test_get_traffic_fetches_request_and_response_bodies_when_requested() {
    let (_server, host, port) = spawn_mock_http_server(vec![
        MockResponse {
            path_contains: "/_bifrost/api/traffic/REQ-69e304e7-000033",
            body_contains: None,
            content_type: "application/json".to_string(),
            body: r#"{"id":"REQ-69e304e7-000033","seq":33}"#.to_string(),
        },
        MockResponse {
            path_contains: "/_bifrost/api/traffic/REQ-69e304e7-000033/request-body",
            body_contains: None,
            content_type: "application/json".to_string(),
            body: r#"{"text":"request body"}"#.to_string(),
        },
        MockResponse {
            path_contains: "/_bifrost/api/traffic/REQ-69e304e7-000033/response-body",
            body_contains: None,
            content_type: "application/json".to_string(),
            body: r#"{"text":"response body"}"#.to_string(),
        },
    ])
    .await;

    let executor = RemoteInvokeExecutor::new(&host, port);
    let args = CommandArgs {
        id: Some("REQ-69e304e7-000033".to_string()),
        request_body: Some(true),
        response_body: Some(true),
        ..Default::default()
    };

    let body = executor
        .get_traffic("REQ-69e304e7-000033", &args)
        .await
        .unwrap();
    assert!(body.contains("\"request_body\":{\"text\":\"request body\"}"));
    assert!(body.contains("\"response_body\":{\"text\":\"response body\"}"));
}

#[tokio::test]
async fn test_search_stream_formats_incremental_output() {
    let sse_body = concat!(
        "event: progress\n",
        "data: {\"total_searched\":12,\"total_matched\":0}\n\n",
        "event: result\n",
        "data: {\"record\":{\"id\":\"REQ-1\",\"seq\":566961,\"m\":\"GET\",\"h\":\"api.example.com\",\"p\":\"/nextoncall/profile\",\"s\":200,\"res_sz\":256,\"dur\":18,\"proto\":\"https\"},\"matches\":[{\"field\":\"url\",\"preview\":\"/nextoncall/profile\"},{\"field\":\"response_body\",\"preview\":\"hello nextoncall\"}]}\n\n",
        "event: done\n",
        "data: {\"total_searched\":12,\"total_matched\":1,\"has_more\":false}\n\n"
    );
    let (_server, host, port) = spawn_mock_http_server(vec![MockResponse {
        path_contains: "/_bifrost/api/search/stream",
        body_contains: Some("\"max_results\":5"),
        content_type: "text/event-stream".to_string(),
        body: sse_body.to_string(),
    }])
    .await;

    let executor = RemoteInvokeExecutor::new(&host, port);
    let chunks: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&chunks);
    let stdout = executor
        .search_stream("nextoncall", None, Some(5), None, &mut |chunk| {
            let sink = Arc::clone(&sink);
            async move {
                sink.lock().unwrap().push(chunk);
                Ok(())
            }
        })
        .await
        .unwrap();

    let joined_chunks: String = {
        let guard = chunks.lock().unwrap();
        let mut buf: Vec<u8> = Vec::new();
        for c in guard.iter() {
            buf.extend_from_slice(c);
        }
        String::from_utf8(buf).expect("utf8 chunks")
    };
    assert!(joined_chunks.contains("event: progress"));
    assert!(joined_chunks.contains("\"total_searched\":12"));
    assert!(joined_chunks.contains("event: result"));
    assert!(joined_chunks.contains("\"seq\":566961"));
    assert!(joined_chunks.contains("/nextoncall/profile"));
    assert!(joined_chunks.contains("event: done"));
    assert!(joined_chunks.contains("\"total_matched\":1"));
    assert_eq!(stdout, joined_chunks);
}

#[tokio::test]
async fn test_search_stream_forwards_max_scan_to_executor() {
    let sse_body = concat!(
        "event: done\n",
        "data: {\"total_searched\":20,\"total_matched\":0,\"has_more\":true}\n\n"
    );
    let (_server, host, port) = spawn_mock_http_server(vec![MockResponse {
        path_contains: "/_bifrost/api/search/stream",
        body_contains: Some("\"max_scan\":20"),
        content_type: "text/event-stream".to_string(),
        body: sse_body.to_string(),
    }])
    .await;

    let executor = RemoteInvokeExecutor::new(&host, port);
    let stdout = executor
        .search_stream("nextoncall", None, Some(2), Some(20), &mut |_chunk| async {
            Ok(())
        })
        .await
        .unwrap();

    assert!(stdout.contains("event: done"));
    assert!(stdout.contains("\"total_searched\":20"));
    assert!(stdout.contains("\"has_more\":true"));
}

struct MockResponse {
    path_contains: &'static str,
    body_contains: Option<&'static str>,
    content_type: String,
    body: String,
}

async fn spawn_mock_http_server(
    responses: Vec<MockResponse>,
) -> (tokio::task::JoinHandle<()>, String, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
    let queue_for_task = Arc::clone(&queue);

    let handle = tokio::spawn(async move {
        loop {
            let response = {
                let mut guard = queue_for_task.lock().unwrap();
                guard.pop_front()
            };
            let Some(response) = response else {
                break;
            };

            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let read = socket.read(&mut buf).await.unwrap();
            let request_text = String::from_utf8_lossy(&buf[..read]);
            assert!(
                request_text.contains(response.path_contains),
                "expected request to contain {:?}, got {:?}",
                response.path_contains,
                request_text.lines().next().unwrap_or_default()
            );
            if let Some(body_contains) = response.body_contains {
                assert!(
                    request_text.contains(body_contains),
                    "expected request body to contain {:?}, got {:?}",
                    body_contains,
                    request_text
                );
            }

            let http_response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.content_type,
                response.body.len(),
                response.body
            );
            socket.write_all(http_response.as_bytes()).await.unwrap();
        }
    });

    (handle, addr.ip().to_string(), addr.port())
}
