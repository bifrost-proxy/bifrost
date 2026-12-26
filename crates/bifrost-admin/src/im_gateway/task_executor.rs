use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::Stdio;
use std::time::Duration;

use bifrost_core::text::truncate_chars_with_suffix;
use sha1::{Digest, Sha1};
use tokio::io::AsyncReadExt;
use tokio::process::Command as TokioCommand;
use tracing::{debug, info, warn};

use super::types::{ImTaskExecutionRequest, ImTaskRun, TaskRunStatus, TaskScript, TriggerSource};

/// Result of matching an event to a route, carrying named captures from regex.
/// Used by the event router to pass match context into the executor.
#[derive(Debug, Clone, Default)]
pub struct MatchContext {
    pub named_captures: BTreeMap<String, String>,
    pub message_text: Option<String>,
}

/// Raw outcome of executing a shell/script command via `ImTaskExecutor::execute_raw`.
#[derive(Debug, Clone)]
pub struct ScriptExecutionResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

/// Failure category returned by `ImTaskExecutor::execute_raw`.
#[derive(Debug, Clone)]
pub enum ScriptExecutionError {
    Preparation(String),
    Execution(String),
    Timeout { timeout_ms: u64, duration_ms: u64 },
}

pub struct ImTaskExecutor;

impl ImTaskExecutor {
    /// Execute a `TaskScript` directly with timeout, bounded stdout/stderr capture,
    /// cross-platform clean invocation (no Windows batch echo noise), and automatic
    /// temp-file cleanup. Shared by both Script tasks and Manager preflight gates.
    pub async fn execute_raw(
        script: &TaskScript,
        provider_id: &str,
        trigger_source: TriggerSource,
        timeout_ms: u64,
        max_output_bytes: u64,
        match_context: &MatchContext,
        extra_env: &BTreeMap<String, String>,
    ) -> Result<ScriptExecutionResult, ScriptExecutionError> {
        let started_at = current_time_ms();
        let is_temp_script_text = script.script_text.is_some();
        let script_path =
            Self::prepare_script(script).map_err(ScriptExecutionError::Preparation)?;

        let mut env = Self::build_env(script, provider_id, trigger_source, match_context);
        for (key, value) in extra_env {
            env.insert(key.clone(), value.clone());
        }

        let timeout = Duration::from_millis(timeout_ms.max(1));
        let max_output = max_output_bytes as usize;

        let outcome = tokio::time::timeout(
            timeout,
            Self::run_script(
                &script_path,
                is_temp_script_text,
                &script.cwd,
                &env,
                max_output,
            ),
        )
        .await;

        if is_temp_script_text {
            let _ = std::fs::remove_file(&script_path);
        }

        let duration_ms = current_time_ms().saturating_sub(started_at);
        match outcome {
            Ok(Ok((exit_code, stdout, stderr))) => Ok(ScriptExecutionResult {
                exit_code,
                stdout,
                stderr,
                duration_ms,
            }),
            Ok(Err(error)) => Err(ScriptExecutionError::Execution(error)),
            Err(_) => {
                warn!(timeout_ms, "task execution timed out");
                Err(ScriptExecutionError::Timeout {
                    timeout_ms,
                    duration_ms,
                })
            }
        }
    }

    /// Execute a task script and produce an `ImTaskRun` record.
    ///
    /// The executor:
    /// 1. Prepares the script (tempfile for `script_text`, direct path for `script_file`)
    /// 2. Builds environment variables (user-defined + IM-specific)
    /// 3. Spawns the child process with timeout
    /// 4. Captures stdout/stderr up to `max_output_bytes`
    /// 5. Computes SHA1 digests of full output
    /// 6. Returns a completed `ImTaskRun`
    pub async fn execute(
        request: &ImTaskExecutionRequest,
        run_id: String,
        route_id: Option<String>,
        schedule_id: Option<String>,
        match_context: &MatchContext,
    ) -> ImTaskRun {
        let now_ms = current_time_ms();
        let mut run = ImTaskRun {
            run_id,
            trigger_source: request.trigger_source,
            route_id,
            schedule_id,
            provider_id: Some(request.provider_id.clone()),
            target_id: None,
            status: TaskRunStatus::Running,
            started_at: now_ms,
            ended_at: None,
            duration_ms: None,
            exit_code: None,
            input_preview: Some(super::types::script_task_input_preview(&request.script)),
            stdout_preview: None,
            stderr_preview: None,
            stdout_digest: None,
            stderr_digest: None,
            error: None,
            task_type: Some(super::types::ScheduleTaskType::Script),
            runner_id: None,
            agent_final_response: None,
            agent_tool_calls: Vec::new(),
            agent_plan_steps: None,
            delivery_status: None,
            misfired: None,
            scheduled_for_at: None,
        };

        let empty_extra_env = BTreeMap::new();
        match Self::execute_raw(
            &request.script,
            &request.provider_id,
            request.trigger_source,
            request.timeout_ms,
            request.max_output_bytes,
            match_context,
            &empty_extra_env,
        )
        .await
        {
            Ok(result) => {
                let ended = current_time_ms();
                run.exit_code = Some(result.exit_code);
                run.stdout_preview = truncate_preview(&result.stdout, 4096);
                run.stderr_preview = truncate_preview(&result.stderr, 4096);
                run.stdout_digest = (!result.stdout.is_empty()).then(|| sha1_hex(&result.stdout));
                run.stderr_digest = (!result.stderr.is_empty()).then(|| sha1_hex(&result.stderr));
                run.status = if result.exit_code == 0 {
                    TaskRunStatus::Success
                } else {
                    TaskRunStatus::Failed
                };
                run.ended_at = Some(ended);
                run.duration_ms = Some(ended.saturating_sub(run.started_at));
            }
            Err(ScriptExecutionError::Preparation(e)) => {
                let ended = current_time_ms();
                run.status = TaskRunStatus::Failed;
                run.error = Some(format!("script preparation failed: {e}"));
                run.ended_at = Some(ended);
                run.duration_ms = Some(ended.saturating_sub(run.started_at));
            }
            Err(ScriptExecutionError::Execution(e)) => {
                let ended = current_time_ms();
                run.status = TaskRunStatus::Failed;
                run.error = Some(format!("execution error: {e}"));
                run.ended_at = Some(ended);
                run.duration_ms = Some(ended.saturating_sub(run.started_at));
            }
            Err(ScriptExecutionError::Timeout { timeout_ms, .. }) => {
                let ended = current_time_ms();
                run.status = TaskRunStatus::Timeout;
                run.error = Some(format!("timeout after {timeout_ms}ms"));
                run.ended_at = Some(ended);
                run.duration_ms = Some(ended.saturating_sub(run.started_at));
            }
        }

        debug!(
            run_id = %run.run_id,
            status = ?run.status,
            duration_ms = ?run.duration_ms,
            "task execution completed"
        );

        run
    }

    /// Prepare script for execution. Returns the path to the script file.
    fn prepare_script(script: &TaskScript) -> Result<String, String> {
        if let Some(ref text) = script.script_text {
            let extension = if cfg!(windows) { "cmd" } else { "sh" };
            let tmp_path = std::env::temp_dir().join(format!(
                "bifrost-im-script-{}.{}",
                uuid::Uuid::new_v4().as_simple(),
                extension
            ));
            let mut file = std::fs::File::create(&tmp_path)
                .map_err(|e| format!("failed to create temp script file: {e}"))?;
            if cfg!(windows) {
                let trimmed_lower = text.trim_start().to_ascii_lowercase();
                if !trimmed_lower.starts_with("@echo off") {
                    file.write_all(b"@echo off\r\n")
                        .map_err(|e| format!("failed to write script header: {e}"))?;
                }
            }
            file.write_all(text.as_bytes())
                .map_err(|e| format!("failed to write script to temp file: {e}"))?;
            file.flush()
                .map_err(|e| format!("failed to flush temp file: {e}"))?;

            // Make executable on Unix
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755));
            }

            Ok(tmp_path.to_string_lossy().into_owned())
        } else if let Some(ref file) = script.script_file {
            let expanded = expand_tilde_path(file);
            // Validate the script file exists
            if !std::path::Path::new(&expanded).exists() {
                return Err(format!("script_file not found: {file}"));
            }
            Ok(expanded)
        } else {
            Err("neither script_text nor script_file provided".to_string())
        }
    }

    /// Build environment variables for the script execution.
    fn build_env(
        script: &TaskScript,
        provider_id: &str,
        trigger_source: TriggerSource,
        match_context: &MatchContext,
    ) -> BTreeMap<String, String> {
        let mut env = script.env.clone();

        // IM-specific environment variables
        env.insert(
            "BIFROST_IM_PROVIDER_ID".to_string(),
            provider_id.to_string(),
        );
        env.insert(
            "BIFROST_IM_TRIGGER_SOURCE".to_string(),
            trigger_source_str(trigger_source).to_string(),
        );

        // Message text if available
        if let Some(ref text) = match_context.message_text {
            env.insert("BIFROST_IM_MESSAGE_TEXT".to_string(), text.clone());
        }

        // Named regex captures as BIFROST_IM_MATCH_{NAME}
        for (name, value) in &match_context.named_captures {
            let key = format!("BIFROST_IM_MATCH_{}", name.to_uppercase());
            env.insert(key, value.clone());
        }

        apply_windows_python_utf8_defaults(&mut env, cfg!(windows), |key| {
            std::env::var_os(key).is_some()
        });

        env
    }

    /// Spawn and run the script, returning (exit_code, stdout, stderr).
    async fn run_script(
        script_path: &str,
        is_temp_script_text: bool,
        cwd: &Option<String>,
        env: &BTreeMap<String, String>,
        max_output_bytes: usize,
    ) -> Result<(i32, String, String), String> {
        let mut command = build_script_command(script_path, is_temp_script_text);

        if let Some(ref dir) = cwd {
            command.current_dir(expand_tilde_path(dir));
        }

        // Set environment variables
        for (key, value) in env {
            command.env(key, value);
        }

        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        command.stdin(Stdio::null());

        // Kill on drop ensures child is terminated if future is dropped (timeout)
        command.kill_on_drop(true);

        let mut child = command
            .spawn()
            .map_err(|e| format!("failed to spawn process: {e}"))?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        // Read stdout and stderr concurrently with size limits so large stderr cannot deadlock stdout.
        let (stdout_buf, stderr_buf) = tokio::join!(
            read_bounded_stream(stdout_pipe, max_output_bytes),
            read_bounded_stream(stderr_pipe, max_output_bytes),
        );

        let status = child
            .wait()
            .await
            .map_err(|e| format!("failed to wait for process: {e}"))?;

        let exit_code = status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&stdout_buf).to_string();
        let stderr = String::from_utf8_lossy(&stderr_buf).to_string();

        info!(
            exit_code,
            stdout_len = stdout.len(),
            stderr_len = stderr.len(),
            "script execution finished"
        );

        Ok((exit_code, stdout, stderr))
    }
}

fn expand_tilde_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed == "~" {
        if let Some(home) = dirs::home_dir() {
            return home.to_string_lossy().into_owned();
        }
    } else if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    trimmed.to_string()
}

fn apply_windows_python_utf8_defaults(
    env: &mut BTreeMap<String, String>,
    is_windows: bool,
    has_parent_env: impl Fn(&str) -> bool,
) {
    if !is_windows {
        return;
    }
    if !env.contains_key("PYTHONUTF8") && !has_parent_env("PYTHONUTF8") {
        env.insert("PYTHONUTF8".to_string(), "1".to_string());
    }
    if !env.contains_key("PYTHONIOENCODING") && !has_parent_env("PYTHONIOENCODING") {
        env.insert("PYTHONIOENCODING".to_string(), "utf-8".to_string());
    }
}

#[cfg(not(windows))]
fn parse_unix_shebang(script_path: &str) -> Option<(String, Vec<String>)> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(script_path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut first_line = String::new();
    let read = reader.read_line(&mut first_line).ok()?;
    if read == 0 {
        return None;
    }
    let rest = first_line.strip_prefix("#!")?.trim();
    if rest.is_empty() {
        return None;
    }
    let mut parts = rest.split_whitespace();
    let program = parts.next()?.to_string();
    let args: Vec<String> = parts.map(ToString::to_string).collect();
    Some((program, args))
}

fn build_script_command(script_path: &str, is_temp_script_text: bool) -> TokioCommand {
    #[cfg(windows)]
    {
        let _ = is_temp_script_text;
        let lower = script_path.to_ascii_lowercase();
        if lower.ends_with(".ps1") {
            let mut command = TokioCommand::new("powershell");
            command
                .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(script_path);
            command
        } else if lower.ends_with(".py") {
            let mut command = TokioCommand::new("python");
            command.arg(script_path);
            command
        } else {
            let mut command = TokioCommand::new("cmd");
            command.args(["/D", "/Q", "/C"]).arg(script_path);
            command
        }
    }
    #[cfg(not(windows))]
    {
        // Invoke the declared shebang interpreter directly when present instead of
        // `execve`'ing a freshly written script file, avoiding macOS Endpoint Security /
        // Gatekeeper stalls on temp scripts while honoring `#!/usr/bin/env python3`, `bash`, etc.
        if let Some((program, args)) = parse_unix_shebang(script_path) {
            let mut command = TokioCommand::new(program);
            command.args(args).arg(script_path);
            return command;
        }

        if is_temp_script_text {
            let mut command = TokioCommand::new("sh");
            command.arg(script_path);
            return command;
        }

        #[cfg(unix)]
        let is_executable_binary = {
            use std::os::unix::fs::PermissionsExt;
            let executable = std::fs::metadata(script_path)
                .map(|meta| meta.permissions().mode() & 0o111 != 0)
                .unwrap_or(false);
            executable
                && std::fs::File::open(script_path)
                    .and_then(|mut file| {
                        use std::io::Read as _;
                        let mut magic = [0u8; 4];
                        let n = file.read(&mut magic)?;
                        Ok(n >= 4
                            && (magic == [0x7f, b'E', b'L', b'F']
                                || matches!(
                                    magic,
                                    [0xcf, 0xfa, 0xed, 0xfe]
                                        | [0xce, 0xfa, 0xed, 0xfe]
                                        | [0xfe, 0xed, 0xfa, 0xcf]
                                        | [0xfe, 0xed, 0xfa, 0xce]
                                        | [0xca, 0xfe, 0xba, 0xbe]
                                )))
                    })
                    .unwrap_or(false)
        };
        #[cfg(not(unix))]
        let is_executable_binary = false;

        if is_executable_binary {
            TokioCommand::new(script_path)
        } else {
            let mut command = TokioCommand::new("sh");
            command.arg(script_path);
            command
        }
    }
}

async fn read_bounded_stream<R>(stream: Option<R>, limit: usize) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let Some(mut reader) = stream else {
        return Vec::new();
    };
    let mut buf = Vec::with_capacity(limit.min(65536));
    let mut tmp = vec![0u8; 8192];
    loop {
        match reader.read(&mut tmp).await {
            Ok(0) => break,
            Ok(n) => {
                let remaining = limit.saturating_sub(buf.len());
                if remaining > 0 {
                    let take = n.min(remaining);
                    buf.extend_from_slice(&tmp[..take]);
                }
            }
            Err(_) => break,
        }
    }
    buf
}

/// Truncate output to a preview string with max length.
pub(crate) fn truncate_preview(output: &str, max_len: usize) -> Option<String> {
    if output.is_empty() {
        return None;
    }
    Some(truncate_chars_with_suffix(
        output,
        max_len,
        "...[truncated]",
    ))
}

/// Compute SHA1 hex digest of a string.
pub(crate) fn sha1_hex(input: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(input.as_bytes());
    let result = hasher.finalize();
    result.iter().fold(String::with_capacity(40), |mut acc, b| {
        use std::fmt::Write;
        let _ = write!(acc, "{:02x}", b);
        acc
    })
}

fn current_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn trigger_source_str(source: TriggerSource) -> &'static str {
    match source {
        TriggerSource::InboundMessage => "inbound_message",
        TriggerSource::Schedule => "schedule",
        TriggerSource::ManualRun => "manual_run",
        TriggerSource::RemoteManualRun => "remote_manual_run",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn success_script_text() -> &'static str {
        "echo hello_from_test"
    }

    fn failure_script_text() -> &'static str {
        "exit 42"
    }

    fn long_running_script_text() -> &'static str {
        if cfg!(windows) {
            "ping -n 60 127.0.0.1 > nul"
        } else {
            "sleep 60"
        }
    }

    #[test]
    fn test_sha1_hex_known_value() {
        assert_eq!(
            sha1_hex("hello"),
            "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d"
        );
    }

    #[test]
    fn test_sha1_hex_empty() {
        assert_eq!(sha1_hex(""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    }

    #[test]
    fn test_truncate_preview_short() {
        let result = truncate_preview("short", 100);
        assert_eq!(result, Some("short".to_string()));
    }

    #[test]
    fn test_truncate_preview_long() {
        let long = "x".repeat(200);
        let result = truncate_preview(&long, 50);
        assert!(result.is_some());
        let r = result.unwrap();
        assert!(r.ends_with("...[truncated]"));
        assert!(r.len() < 200);
    }

    #[test]
    fn test_truncate_preview_empty() {
        assert_eq!(truncate_preview("", 100), None);
    }

    #[test]
    fn test_truncate_preview_multibyte_boundary() {
        let output = "前".repeat(20);
        let result = truncate_preview(&output, 5).expect("preview");

        assert_eq!(result, format!("{}...[truncated]", "前".repeat(5)));
    }

    #[test]
    fn test_build_env_basic() {
        let script = TaskScript {
            script_text: Some("echo hi".to_string()),
            ..Default::default()
        };
        let ctx = MatchContext {
            named_captures: BTreeMap::from([("service".to_string(), "bifrost".to_string())]),
            message_text: Some("/check bifrost".to_string()),
        };
        let env = ImTaskExecutor::build_env(&script, "prov1", TriggerSource::InboundMessage, &ctx);
        assert_eq!(env.get("BIFROST_IM_PROVIDER_ID").unwrap(), "prov1");
        assert_eq!(
            env.get("BIFROST_IM_TRIGGER_SOURCE").unwrap(),
            "inbound_message"
        );
        assert_eq!(env.get("BIFROST_IM_MATCH_SERVICE").unwrap(), "bifrost");
        assert_eq!(
            env.get("BIFROST_IM_MESSAGE_TEXT").unwrap(),
            "/check bifrost"
        );
    }

    #[test]
    fn test_trigger_source_str() {
        assert_eq!(
            trigger_source_str(TriggerSource::InboundMessage),
            "inbound_message"
        );
        assert_eq!(trigger_source_str(TriggerSource::Schedule), "schedule");
        assert_eq!(trigger_source_str(TriggerSource::ManualRun), "manual_run");
        assert_eq!(
            trigger_source_str(TriggerSource::RemoteManualRun),
            "remote_manual_run"
        );
    }

    #[tokio::test]
    async fn test_execute_script_text_success() {
        let request = ImTaskExecutionRequest {
            provider_id: "test_provider".to_string(),
            trigger_source: TriggerSource::ManualRun,
            policy_id: None,
            script_policy_binding: None,
            script: TaskScript {
                script_text: Some(success_script_text().to_string()),
                ..Default::default()
            },
            timeout_ms: 5000,
            max_output_bytes: 4096,
        };

        let run = ImTaskExecutor::execute(
            &request,
            "run_001".to_string(),
            None,
            None,
            &MatchContext::default(),
        )
        .await;

        assert_eq!(run.run_id, "run_001");
        assert_eq!(run.status, TaskRunStatus::Success);
        assert_eq!(run.exit_code, Some(0));
        assert!(run
            .stdout_preview
            .as_deref()
            .unwrap_or("")
            .contains("hello_from_test"));
        assert!(run.ended_at.is_some());
        assert!(run.duration_ms.is_some());
    }

    #[tokio::test]
    async fn test_execute_script_text_failure() {
        let request = ImTaskExecutionRequest {
            provider_id: "test_provider".to_string(),
            trigger_source: TriggerSource::Schedule,
            policy_id: None,
            script_policy_binding: None,
            script: TaskScript {
                script_text: Some(failure_script_text().to_string()),
                ..Default::default()
            },
            timeout_ms: 5000,
            max_output_bytes: 4096,
        };

        let run = ImTaskExecutor::execute(
            &request,
            "run_002".to_string(),
            None,
            Some("sched_1".to_string()),
            &MatchContext::default(),
        )
        .await;

        assert_eq!(run.status, TaskRunStatus::Failed);
        assert_eq!(run.exit_code, Some(42));
    }

    #[tokio::test]
    async fn test_execute_timeout() {
        let request = ImTaskExecutionRequest {
            provider_id: "test_provider".to_string(),
            trigger_source: TriggerSource::ManualRun,
            policy_id: None,
            script_policy_binding: None,
            script: TaskScript {
                script_text: Some(long_running_script_text().to_string()),
                ..Default::default()
            },
            timeout_ms: 100,
            max_output_bytes: 4096,
        };

        let run = ImTaskExecutor::execute(
            &request,
            "run_003".to_string(),
            None,
            None,
            &MatchContext::default(),
        )
        .await;

        assert_eq!(run.status, TaskRunStatus::Timeout);
        assert!(run.error.as_deref().unwrap_or("").contains("timeout"));
    }

    #[test]
    fn test_prepare_script_no_source() {
        let script = TaskScript::default();
        let result = ImTaskExecutor::prepare_script(&script);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("neither"));
    }

    #[test]
    fn test_prepare_script_file_not_found() {
        let script = TaskScript {
            script_file: Some("/nonexistent/path/script.sh".to_string()),
            ..Default::default()
        };
        let result = ImTaskExecutor::prepare_script(&script);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not found"));
    }

    #[test]
    fn test_expand_tilde_path_handles_home_and_literal_paths() {
        assert_eq!(expand_tilde_path("/abs/path.sh"), "/abs/path.sh");
        let expanded = expand_tilde_path("~/check.sh");
        assert!(expanded.ends_with("check.sh"));
        if dirs::home_dir().is_some() {
            assert!(!expanded.starts_with("~/"));
            assert_ne!(expand_tilde_path("~"), "~");
        }
    }

    #[tokio::test]
    async fn test_execute_raw_clean_stdout_extra_env_and_script_file() {
        let temp = tempfile::tempdir().unwrap();
        let script_path = if cfg!(windows) {
            let p = temp.path().join("preflight_check.cmd");
            std::fs::write(&p, "@echo off\r\necho %BIFROST_TEST_MARKER%\r\n").unwrap();
            p
        } else {
            let p = temp.path().join("preflight check.sh");
            std::fs::write(&p, "printf '%s\\n' \"$BIFROST_TEST_MARKER\"\n").unwrap();
            p
        };

        let script = TaskScript {
            script_file: Some(script_path.display().to_string()),
            cwd: Some(temp.path().display().to_string()),
            ..Default::default()
        };
        let extra = BTreeMap::from([("BIFROST_TEST_MARKER".to_string(), "NO_ACTION".to_string())]);
        let res = ImTaskExecutor::execute_raw(
            &script,
            "prov-1",
            TriggerSource::Schedule,
            5_000,
            4096,
            &MatchContext::default(),
            &extra,
        )
        .await
        .expect("script file should execute");
        assert_eq!(res.exit_code, 0);
        assert_eq!(res.stdout.trim(), "NO_ACTION");
        assert!(
            script_path.exists(),
            "script_file must not be deleted after execution"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755));
            let exec_res = ImTaskExecutor::execute_raw(
                &script,
                "prov-1",
                TriggerSource::Schedule,
                5_000,
                4096,
                &MatchContext::default(),
                &extra,
            )
            .await
            .expect("executable script file should run");
            assert_eq!(exec_res.exit_code, 0);
            assert_eq!(exec_res.stdout.trim(), "NO_ACTION");

            let shebang_script = TaskScript {
                script_text: Some("#!/bin/sh\necho SHEBANG_OK\n".to_string()),
                ..Default::default()
            };
            let sb_res = ImTaskExecutor::execute_raw(
                &shebang_script,
                "prov-1",
                TriggerSource::Schedule,
                5_000,
                4096,
                &MatchContext::default(),
                &BTreeMap::new(),
            )
            .await
            .expect("shebang script_text should run");
            assert_eq!(sb_res.exit_code, 0);
            assert_eq!(sb_res.stdout.trim(), "SHEBANG_OK");
        }
    }

    #[test]
    fn test_windows_python_utf8_defaults_inject_only_when_unset() {
        let mut non_win = BTreeMap::new();
        apply_windows_python_utf8_defaults(&mut non_win, false, |_| false);
        assert!(!non_win.contains_key("PYTHONUTF8"));
        assert!(!non_win.contains_key("PYTHONIOENCODING"));

        let mut win_defaults = BTreeMap::new();
        apply_windows_python_utf8_defaults(&mut win_defaults, true, |_| false);
        assert_eq!(
            win_defaults.get("PYTHONUTF8").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            win_defaults.get("PYTHONIOENCODING").map(String::as_str),
            Some("utf-8")
        );

        let mut explicit_script_env = BTreeMap::from([
            ("PYTHONUTF8".to_string(), "0".to_string()),
            ("PYTHONIOENCODING".to_string(), "gbk".to_string()),
        ]);
        apply_windows_python_utf8_defaults(&mut explicit_script_env, true, |_| false);
        assert_eq!(
            explicit_script_env.get("PYTHONUTF8").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            explicit_script_env
                .get("PYTHONIOENCODING")
                .map(String::as_str),
            Some("gbk")
        );

        let mut inherited_parent_env = BTreeMap::new();
        apply_windows_python_utf8_defaults(&mut inherited_parent_env, true, |key| {
            key == "PYTHONUTF8"
        });
        assert!(!inherited_parent_env.contains_key("PYTHONUTF8"));
        assert_eq!(
            inherited_parent_env
                .get("PYTHONIOENCODING")
                .map(String::as_str),
            Some("utf-8")
        );
    }
}
