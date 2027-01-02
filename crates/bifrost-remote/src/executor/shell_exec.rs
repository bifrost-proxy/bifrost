use super::query::append_truncated_bytes;
use super::*;

impl RemoteInvokeExecutor {
    ///   - Error{code, message} on any failure
    ///
    /// When `frame_tx` is closed by the receiver (downstream gone), the
    /// method aborts the child and returns Ok(()) — the assumption is the
    /// receiver no longer cares about this call.
    pub async fn execute_shell_exec_streaming(
        &self,
        command: &RemoteCommand,
        frame_tx: tokio::sync::mpsc::Sender<crate::types::StreamFrame>,
    ) -> Result<()> {
        use crate::types::StreamFrame;
        use base64::Engine as _;

        // Helper: best-effort send; if receiver is gone we abort.
        async fn send_frame(
            tx: &tokio::sync::mpsc::Sender<StreamFrame>,
            frame: StreamFrame,
        ) -> std::result::Result<(), ()> {
            tx.send(frame).await.map_err(|_| ())
        }

        async fn send_error(
            tx: &tokio::sync::mpsc::Sender<StreamFrame>,
            code: &str,
            message: String,
        ) {
            let _ = tx
                .send(StreamFrame::Error {
                    code: code.to_string(),
                    message,
                })
                .await;
        }

        let policy = match self.resolve_shell_policy(command) {
            Ok(p) => p,
            Err(e) => {
                send_error(&frame_tx, "policy_rejected", format!("{e}")).await;
                return Ok(());
            }
        };

        if command.pty.as_ref().map(|pty| pty.enabled).unwrap_or(false)
            && !policy.interactive_allowed
        {
            send_error(
                &frame_tx,
                "policy_rejected",
                format!(
                    "policy '{}' does not allow PTY/interactive shell execution",
                    policy.policy_id
                ),
            )
            .await;
            return Ok(());
        }

        // Timeout split identical to PR#3a.
        let timeouts = effective_timeouts(command.timeout_ms, policy.max_timeout_ms);
        let wall_clock_timeout_ms = timeouts.effective_wall_clock_ms;
        let idle_timeout_ms: u64 = policy.max_idle_ms.unwrap_or(DEFAULT_IDLE_TIMEOUT_MS);
        let timeout_ms = wall_clock_timeout_ms.unwrap_or(u64::MAX);

        // PR#7b Gate 3: exercise the helper at streaming entry.
        // The subscribe-with-from_offset wiring lives on a future handler;
        // here we pass None so this always succeeds but consumes the field.
        if let Err(e) = enforce_allow_resume(policy.allow_resume, None, &policy.policy_id) {
            send_error(&frame_tx, "allow_resume_rejected", format!("{e}")).await;
            return Ok(());
        }

        let start = Instant::now();
        let mut process = match self.build_shell_exec_process(command, &policy) {
            Ok(p) => p,
            Err(e) => {
                send_error(&frame_tx, "spawn_failed", format!("{e}")).await;
                return Ok(());
            }
        };
        process.stdout(Stdio::piped());
        process.stderr(Stdio::piped());
        process.stdin(Stdio::null());
        process.kill_on_drop(true);

        let mut child = match process.spawn() {
            Ok(c) => c,
            Err(e) => {
                send_error(
                    &frame_tx,
                    "spawn_failed",
                    format!("spawn shell.exec failed: {e}"),
                )
                .await;
                return Ok(());
            }
        };
        let mut pg_guard = ShellProcessGroupGuard::new(child.id());
        let mut stdout_reader = match child.stdout.take() {
            Some(r) => r,
            None => {
                send_error(
                    &frame_tx,
                    "spawn_failed",
                    "shell.exec stdout pipe unavailable".to_string(),
                )
                .await;
                let _ = child.kill().await;
                return Ok(());
            }
        };
        let mut stderr_reader = match child.stderr.take() {
            Some(r) => r,
            None => {
                send_error(
                    &frame_tx,
                    "spawn_failed",
                    "shell.exec stderr pipe unavailable".to_string(),
                )
                .await;
                let _ = child.kill().await;
                return Ok(());
            }
        };

        let mut stdout_buf = [0u8; 65536];
        let mut stderr_buf = [0u8; 65536];
        let mut stdout_open = true;
        let mut stderr_open = true;
        let mut exit_status: Option<std::process::ExitStatus> = None;
        let mut stdout_total_bytes: u64 = 0;
        let mut stderr_total_bytes: u64 = 0;
        let mut stdout_hasher = ring::digest::Context::new(&ring::digest::SHA256);
        let mut stderr_hasher = ring::digest::Context::new(&ring::digest::SHA256);
        let mut stdout_seq: u64 = 0;
        let mut stderr_seq: u64 = 0;
        let mut reconnect_sent = false;

        let wall_clock = async {
            match wall_clock_timeout_ms {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(wall_clock);
        // PR#7b Gate 1: independent policy-level wall-clock ceiling.
        let policy_wall_clock = async {
            match policy.max_wall_clock_ms {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(policy_wall_clock);
        let mut idle_deadline =
            tokio::time::Instant::now() + Duration::from_millis(idle_timeout_ms);
        let idle_sleep = tokio::time::sleep_until(idle_deadline);
        tokio::pin!(idle_sleep);
        let reconnect_hint = tokio::time::sleep(Duration::from_millis(RELAY_RECONNECT_HINT_MS));
        tokio::pin!(reconnect_hint);
        let mut heartbeat = tokio::time::interval(Duration::from_millis(HEARTBEAT_INTERVAL_MS));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let _ = heartbeat.tick().await;

        loop {
            tokio::select! {
                _ = &mut wall_clock => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    send_error(
                        &frame_tx,
                        "wall_clock_timeout",
                        format!(
                            "shell.exec wall-clock timeout after {timeout_ms} ms (policy '{}'){}",
                            policy.policy_id,
                            timeout_policy_note(timeouts)
                        ),
                    ).await;
                    return Ok(());
                }
                // PR#7b Gate 1: policy-level wall-clock ceiling, independent of request timeout.
                _ = &mut policy_wall_clock => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    let policy_ms = policy.max_wall_clock_ms.unwrap_or(0);
                    send_error(
                        &frame_tx,
                        "wall_clock_exceeded",
                        format!(
                            "shell.exec exceeded policy max_wall_clock_ms = {policy_ms} ms (policy '{}'){}",
                            policy.policy_id,
                            timeout_policy_note(timeouts)
                        ),
                    ).await;
                    return Ok(());
                }
                _ = &mut idle_sleep => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    send_error(
                        &frame_tx,
                        "idle_timeout",
                        format!(
                            "shell.exec idle timeout after {idle_timeout_ms} ms of no output (policy '{}')",
                            policy.policy_id
                        ),
                    ).await;
                    return Ok(());
                }
                _ = &mut reconnect_hint, if !reconnect_sent => {
                    reconnect_sent = true;
                    if send_frame(&frame_tx, StreamFrame::Reconnect {
                        reason: "relay-wall-clock".to_string(),
                        stdout_offset: stdout_total_bytes,
                        stderr_offset: stderr_total_bytes,
                    }).await.is_err() {
                        let _ = child.kill().await;
                        return Ok(());
                    }
                }
                _ = heartbeat.tick() => {
                    if send_frame(&frame_tx, StreamFrame::Heartbeat {
                        ts: chrono::Utc::now().timestamp_millis() as u64,
                        stdout_offset: Some(stdout_total_bytes),
                        stderr_offset: Some(stderr_total_bytes),
                    }).await.is_err() {
                        let _ = child.kill().await;
                        return Ok(());
                    }
                }
                wait_result = child.wait(), if exit_status.is_none() => {
                    match wait_result {
                        Ok(status) => {
                            pg_guard.disarm();
                            exit_status = Some(status);
                            if !stdout_open && !stderr_open { break; }
                        }
                        Err(e) => {
                            send_error(&frame_tx, "wait_failed", format!("wait shell.exec failed: {e}")).await;
                            return Ok(());
                        }
                    }
                }
                read = stdout_reader.read(&mut stdout_buf), if stdout_open => {
                    match read {
                        Ok(0) => {
                            stdout_open = false;
                            if exit_status.is_some() && !stderr_open { break; }
                        }
                        Ok(n) => {
                            idle_deadline = tokio::time::Instant::now()
                                + Duration::from_millis(idle_timeout_ms);
                            idle_sleep.as_mut().reset(idle_deadline);
                            let offset = stdout_total_bytes;
                            stdout_total_bytes += n as u64;
                            stdout_hasher.update(&stdout_buf[..n]);
                            // PR#7b Gate 2: cumulative stdout+stderr byte cap.
                            if let Some(cap) = policy.max_output_bytes_total {
                                if stdout_total_bytes + stderr_total_bytes > cap {
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                    send_error(
                                        &frame_tx,
                                        "output_bytes_exceeded",
                                        format!(
                                            "shell.exec exceeded policy max_output_bytes_total = {cap} bytes (policy '{}')",
                                            policy.policy_id
                                        ),
                                    ).await;
                                    return Ok(());
                                }
                            }
                            let data_b64 = base64::engine::general_purpose::STANDARD
                                .encode(&stdout_buf[..n]);
                            let seq = stdout_seq;
                            stdout_seq += 1;
                            // back-pressure: this await blocks on slow consumer.
                            if send_frame(&frame_tx, StreamFrame::Stdout {
                                seq, offset, data_b64,
                            }).await.is_err() {
                                let _ = child.kill().await;
                                return Ok(());
                            }
                        }
                        Err(e) => {
                            send_error(&frame_tx, "read_failed",
                                format!("read shell.exec stdout failed: {e}")).await;
                            let _ = child.kill().await;
                            return Ok(());
                        }
                    }
                }
                read = stderr_reader.read(&mut stderr_buf), if stderr_open => {
                    match read {
                        Ok(0) => {
                            stderr_open = false;
                            if exit_status.is_some() && !stdout_open { break; }
                        }
                        Ok(n) => {
                            idle_deadline = tokio::time::Instant::now()
                                + Duration::from_millis(idle_timeout_ms);
                            idle_sleep.as_mut().reset(idle_deadline);
                            let offset = stderr_total_bytes;
                            stderr_total_bytes += n as u64;
                            stderr_hasher.update(&stderr_buf[..n]);
                            // PR#7b Gate 2: cumulative stdout+stderr byte cap.
                            if let Some(cap) = policy.max_output_bytes_total {
                                if stdout_total_bytes + stderr_total_bytes > cap {
                                    let _ = child.kill().await;
                                    let _ = child.wait().await;
                                    send_error(
                                        &frame_tx,
                                        "output_bytes_exceeded",
                                        format!(
                                            "shell.exec exceeded policy max_output_bytes_total = {cap} bytes (policy '{}')",
                                            policy.policy_id
                                        ),
                                    ).await;
                                    return Ok(());
                                }
                            }
                            let data_b64 = base64::engine::general_purpose::STANDARD
                                .encode(&stderr_buf[..n]);
                            let seq = stderr_seq;
                            stderr_seq += 1;
                            if send_frame(&frame_tx, StreamFrame::Stderr {
                                seq, offset, data_b64,
                            }).await.is_err() {
                                let _ = child.kill().await;
                                return Ok(());
                            }
                        }
                        Err(e) => {
                            send_error(&frame_tx, "read_failed",
                                format!("read shell.exec stderr failed: {e}")).await;
                            let _ = child.kill().await;
                            return Ok(());
                        }
                    }
                }
            }
        }

        let status = match exit_status {
            Some(s) => s,
            None => match child.wait().await {
                Ok(s) => s,
                Err(e) => {
                    send_error(
                        &frame_tx,
                        "wait_failed",
                        format!("wait shell.exec failed: {e}"),
                    )
                    .await;
                    return Ok(());
                }
            },
        };

        let stdout_sha256 = {
            let d = stdout_hasher.finish();
            let mut out = String::with_capacity(64);
            for b in d.as_ref() {
                out.push_str(&format!("{b:02x}"));
            }
            out
        };
        let stderr_sha256 = {
            let d = stderr_hasher.finish();
            let mut out = String::with_capacity(64);
            for b in d.as_ref() {
                out.push_str(&format!("{b:02x}"));
            }
            out
        };

        let _ = send_frame(
            &frame_tx,
            StreamFrame::Done {
                exit_code: status.code().unwrap_or(-1),
                total_stdout: stdout_total_bytes,
                total_stderr: stderr_total_bytes,
                stdout_sha256,
                stderr_sha256,
                duration_ms: start.elapsed().as_millis() as u64,
                stdout_object: None,
                stderr_object: None,
            },
        )
        .await;

        Ok(())
    }

    pub(super) async fn execute_shell_exec<F, Fut>(
        &self,
        command: &RemoteCommand,
        stdin_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
        on_stdout: &mut F,
    ) -> Result<RemoteInvokeResponse>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let policy = self.resolve_shell_policy(command)?;

        if command.pty.as_ref().map(|pty| pty.enabled).unwrap_or(false)
            && !policy.interactive_allowed
        {
            return Err(BifrostError::Config(format!(
                "policy '{}' does not allow PTY/interactive shell execution",
                policy.policy_id
            )));
        }

        if command
            .stdin_mode
            .is_some_and(|mode| mode != crate::types::StdinMode::None)
            && !policy.stdin_allowed
        {
            return Err(BifrostError::Config(format!(
                "policy '{}' does not allow stdin for shell.exec",
                policy.policy_id
            )));
        }

        let start = Instant::now();
        // PR#3a: split single wall-clock timeout into (wall_clock, idle).
        let timeouts = effective_timeouts(command.timeout_ms, policy.max_timeout_ms);
        let wall_clock_timeout_ms = timeouts.effective_wall_clock_ms;
        let idle_timeout_ms: u64 = policy.max_idle_ms.unwrap_or(DEFAULT_IDLE_TIMEOUT_MS);
        let timeout_ms = wall_clock_timeout_ms.unwrap_or(u64::MAX);
        if command.pty.as_ref().is_some_and(|pty| pty.enabled) {
            return self
                .execute_shell_exec_pty(
                    command,
                    stdin_rx,
                    on_stdout,
                    &policy,
                    wall_clock_timeout_ms,
                    idle_timeout_ms,
                    timeout_ms,
                    timeouts,
                    start,
                )
                .await;
        }
        let mut process = self.build_shell_exec_process(command, &policy)?;
        process.stdout(Stdio::piped());
        process.stderr(Stdio::piped());
        if stdin_rx.is_some() {
            process.stdin(Stdio::piped());
        } else {
            process.stdin(Stdio::null());
        }
        process.kill_on_drop(true);

        let mut child = process
            .spawn()
            .map_err(|e| BifrostError::Network(format!("spawn shell.exec failed: {}", e)))?;
        let mut pg_guard = ShellProcessGroupGuard::new(child.id());
        if let Some(mut stdin_rx) = stdin_rx {
            if let Some(mut child_stdin) = child.stdin.take() {
                tokio::spawn(async move {
                    while let Some(bytes) = stdin_rx.recv().await {
                        if child_stdin.write_all(&bytes).await.is_err() {
                            break;
                        }
                        if child_stdin.flush().await.is_err() {
                            break;
                        }
                    }
                });
            }
        }
        let mut stdout_reader = child.stdout.take().ok_or_else(|| {
            BifrostError::Network("shell.exec stdout pipe unavailable".to_string())
        })?;
        let mut stderr_reader = child.stderr.take().ok_or_else(|| {
            BifrostError::Network("shell.exec stderr pipe unavailable".to_string())
        })?;

        let mut stdout_buf = [0u8; 65536]; // PR#2: 4 KiB -> 64 KiB to reduce syscall / SSE-event overhead on large outputs
        let mut stderr_buf = [0u8; 65536]; // PR#2: 4 KiB -> 64 KiB, see stdout_buf rationale
        let mut stdout_open = true;
        let mut stderr_open = true;
        let mut exit_status = None;
        let mut stdout_preview = Vec::new();
        let mut stderr_preview = Vec::new();
        // // PR#2 source-of-truth hashing: track full byte totals + SHA-256 of
        // the *complete* stdout/stderr streams, independent of the capped
        // `stdout_preview` / `stderr_preview` inline buffers. This lets
        // callers detect truncation and verify reassembled streams even
        // when the inline preview was clipped by `max_output_bytes`.
        let mut stdout_total_bytes: u64 = 0;
        let mut stderr_total_bytes: u64 = 0;
        let mut stdout_hasher = ring::digest::Context::new(&ring::digest::SHA256);
        let mut stderr_hasher = ring::digest::Context::new(&ring::digest::SHA256);
        // PR#3a: wall-clock future (optional) + idle future + heartbeat tick.
        let wall_clock = async {
            match wall_clock_timeout_ms {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(wall_clock);
        // PR#7b Gate 1 (legacy path): independent policy-level wall-clock ceiling.
        let policy_wall_clock = async {
            match policy.max_wall_clock_ms {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(policy_wall_clock);
        let mut idle_deadline =
            tokio::time::Instant::now() + Duration::from_millis(idle_timeout_ms);
        let idle_sleep = tokio::time::sleep_until(idle_deadline);
        tokio::pin!(idle_sleep);
        let mut heartbeat = tokio::time::interval(Duration::from_millis(HEARTBEAT_INTERVAL_MS));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let _ = heartbeat.tick().await; // swallow immediate tick

        loop {
            tokio::select! {
                _ = &mut wall_clock => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(BifrostError::Network(format!(
                        "shell.exec wall-clock timeout after {} ms (policy '{}'){}",
                        timeout_ms,
                        policy.policy_id,
                        timeout_policy_note(timeouts)
                    )));
                }
                // PR#7b Gate 1 (legacy path): policy-level wall-clock ceiling.
                _ = &mut policy_wall_clock => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    let policy_ms = policy.max_wall_clock_ms.unwrap_or(0);
                    return Err(BifrostError::Network(format!(
                        "shell.exec exceeded policy max_wall_clock_ms = {} ms (policy '{}'){}",
                        policy_ms,
                        policy.policy_id,
                        timeout_policy_note(timeouts)
                    )));
                }
                _ = &mut idle_sleep => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(BifrostError::Network(format!(
                        "shell.exec idle timeout after {} ms of no output (policy '{}')",
                        idle_timeout_ms, policy.policy_id
                    )));
                }
                _ = heartbeat.tick() => {
                    // PR#3a: hook for PR#3b StreamFrame::Heartbeat. Does
                    // NOT reset idle_deadline — liveness must come from
                    // actual process output, not from our own tick.
                }
                wait_result = child.wait(), if exit_status.is_none() => {
                    pg_guard.disarm();
                    exit_status = Some(wait_result.map_err(|e| {
                        BifrostError::Network(format!("wait shell.exec failed: {}", e))
                    })?);
                    if !stdout_open && !stderr_open {
                        break;
                    }
                }
                read = stdout_reader.read(&mut stdout_buf), if stdout_open => {
                    let read = read.map_err(|e| {
                        BifrostError::Network(format!("read shell.exec stdout failed: {}", e))
                    })?;
                    if read == 0 {
                        stdout_open = false;
                        if exit_status.is_some() && !stderr_open {
                            break;
                        }
                    } else {
                        // PR#3a: real stdout read resets the idle deadline.
                        idle_deadline = tokio::time::Instant::now()
                            + Duration::from_millis(idle_timeout_ms);
                        idle_sleep.as_mut().reset(idle_deadline);
                        // PR#2: hash + total BEFORE the cap
                        stdout_total_bytes += read as u64;
                        stdout_hasher.update(&stdout_buf[..read]);
                        // PR#7b Gate 2 (legacy path): cumulative stdout+stderr byte cap.
                        if let Some(cap) = policy.max_output_bytes_total {
                            if stdout_total_bytes + stderr_total_bytes > cap {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                return Err(BifrostError::Network(format!(
                                    "shell.exec exceeded policy max_output_bytes_total = {} bytes (policy '{}')",
                                    cap, policy.policy_id
                                )));
                            }
                        }
                        append_truncated_bytes(
                            &mut stdout_preview,
                            &stdout_buf[..read],
                            policy.max_output_bytes,
                        );
                        on_stdout(stdout_buf[..read].to_vec()).await?;
                    }
                }
                read = stderr_reader.read(&mut stderr_buf), if stderr_open => {
                    let read = read.map_err(|e| {
                        BifrostError::Network(format!("read shell.exec stderr failed: {}", e))
                    })?;
                    if read == 0 {
                        stderr_open = false;
                        if exit_status.is_some() && !stdout_open {
                            break;
                        }
                    } else {
                        // PR#3a: real stderr read resets the idle deadline.
                        idle_deadline = tokio::time::Instant::now()
                            + Duration::from_millis(idle_timeout_ms);
                        idle_sleep.as_mut().reset(idle_deadline);
                        // PR#2: hash + total BEFORE the cap
                        stderr_total_bytes += read as u64;
                        stderr_hasher.update(&stderr_buf[..read]);
                        // PR#7b Gate 2 (legacy path): cumulative stdout+stderr byte cap.
                        if let Some(cap) = policy.max_output_bytes_total {
                            if stdout_total_bytes + stderr_total_bytes > cap {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                return Err(BifrostError::Network(format!(
                                    "shell.exec exceeded policy max_output_bytes_total = {} bytes (policy '{}')",
                                    cap, policy.policy_id
                                )));
                            }
                        }
                        append_truncated_bytes(
                            &mut stderr_preview,
                            &stderr_buf[..read],
                            policy.max_output_bytes,
                        );
                    }
                }
            }
        }

        let status = if let Some(status) = exit_status {
            status
        } else {
            child
                .wait()
                .await
                .map_err(|e| BifrostError::Network(format!("wait shell.exec failed: {}", e)))?
        };
        let stdout = String::from_utf8_lossy(&stdout_preview).into_owned();
        let stderr = String::from_utf8_lossy(&stderr_preview).into_owned();

        // PR#2: source-of-truth fields independent of the inline preview.
        let stdout_sha256_full_hex = {
            let digest = stdout_hasher.finish();
            if stdout_total_bytes > 0 {
                let mut out = String::with_capacity(64);
                for b in digest.as_ref() {
                    out.push_str(&format!("{b:02x}"));
                }
                Some(out)
            } else {
                None
            }
        };
        let stderr_sha256_full_hex = {
            let digest = stderr_hasher.finish();
            if stderr_total_bytes > 0 {
                let mut out = String::with_capacity(64);
                for b in digest.as_ref() {
                    out.push_str(&format!("{b:02x}"));
                }
                Some(out)
            } else {
                None
            }
        };
        let stdout_truncated_flag = (stdout_total_bytes as usize) > stdout_preview.len();
        let stderr_truncated_flag = (stderr_total_bytes as usize) > stderr_preview.len();
        Ok(RemoteInvokeResponse {
            exit_code: status.code().unwrap_or(-1),
            stdout: (!stdout.is_empty()).then_some(stdout.clone()),
            stderr: (!stderr.is_empty()).then_some(stderr.clone()),
            stdout_digest: (!stdout.is_empty()).then(|| sha1_hex(&stdout)),
            stderr_digest: (!stderr.is_empty()).then(|| sha1_hex(&stderr)),
            duration_ms: start.elapsed().as_millis() as u64,
            stdout_total_bytes: (stdout_total_bytes > 0).then_some(stdout_total_bytes),
            stderr_total_bytes: (stderr_total_bytes > 0).then_some(stderr_total_bytes),
            stdout_sha256_full: stdout_sha256_full_hex,
            stderr_sha256_full: stderr_sha256_full_hex,
            stdout_truncated: Some(stdout_truncated_flag),
            stderr_truncated: Some(stderr_truncated_flag),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_shell_exec_pty<F, Fut>(
        &self,
        command: &RemoteCommand,
        stdin_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
        mut on_stdout: F,
        policy: &ResolvedShellPolicy,
        wall_clock_timeout_ms: Option<u64>,
        idle_timeout_ms: u64,
        timeout_ms: u64,
        timeouts: EffectiveTimeouts,
        start: Instant,
    ) -> Result<RemoteInvokeResponse>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let spec = self.build_shell_exec_process_spec(command, policy)?;
        let pty_req = command
            .pty
            .as_ref()
            .ok_or_else(|| BifrostError::Config("shell.exec pty request missing".to_string()))?;
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: pty_req.rows.unwrap_or(24).max(1),
                cols: pty_req.cols.unwrap_or(80).max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| BifrostError::Network(format!("open shell.exec PTY failed: {e}")))?;

        let mut builder = CommandBuilder::new(&spec.program);
        builder.args(&spec.args);
        if let Some(cwd) = &spec.cwd {
            builder.cwd(cwd);
        }
        if !spec.inherit_env {
            builder.env_clear();
            #[cfg(windows)]
            {
                for key in &["SystemRoot", "SystemDrive"] {
                    if let Ok(val) = std::env::var(key) {
                        builder.env(key, &val);
                    }
                }
            }
        }
        for (key, value) in &spec.env {
            builder.env(key, value);
        }

        for key in self.private_shell_env() {
            builder.env_remove(key);
        }
        let mut child = pair
            .slave
            .spawn_command(builder)
            .map_err(|e| BifrostError::Network(format!("spawn shell.exec PTY failed: {e}")))?;
        let mut killer = child.clone_killer();
        let mut reader = pair.master.try_clone_reader().map_err(|e| {
            BifrostError::Network(format!("clone shell.exec PTY reader failed: {e}"))
        })?;
        let (output_tx, mut output_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        std::thread::Builder::new()
            .name("bifrost-remote-pty-reader".to_string())
            .spawn(move || {
                let mut buf = [0_u8; 65536];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if output_tx.blocking_send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| BifrostError::Network(format!("spawn PTY reader thread failed: {e}")))?;

        if let Some(mut stdin_rx) = stdin_rx {
            let mut writer = pair.master.take_writer().map_err(|e| {
                BifrostError::Network(format!("open shell.exec PTY writer failed: {e}"))
            })?;
            std::thread::Builder::new()
                .name("bifrost-remote-pty-stdin".to_string())
                .spawn(move || {
                    while let Some(bytes) = stdin_rx.blocking_recv() {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                        if writer.flush().is_err() {
                            break;
                        }
                    }
                })
                .map_err(|e| {
                    BifrostError::Network(format!("spawn PTY stdin thread failed: {e}"))
                })?;
        }

        let mut wait_task = tokio::task::spawn_blocking(move || child.wait());
        let mut output_open = true;
        let mut exit_status: Option<portable_pty::ExitStatus> = None;
        let mut stdout_preview = Vec::new();
        let mut stdout_total_bytes: u64 = 0;
        let mut stdout_hasher = ring::digest::Context::new(&ring::digest::SHA256);

        let wall_clock = async {
            match wall_clock_timeout_ms {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(wall_clock);
        let policy_wall_clock = async {
            match policy.max_wall_clock_ms {
                Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(policy_wall_clock);
        let mut idle_deadline =
            tokio::time::Instant::now() + Duration::from_millis(idle_timeout_ms);
        let idle_sleep = tokio::time::sleep_until(idle_deadline);
        tokio::pin!(idle_sleep);
        let mut heartbeat = tokio::time::interval(Duration::from_millis(HEARTBEAT_INTERVAL_MS));
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let _ = heartbeat.tick().await;

        let post_exit_sleep = tokio::time::sleep(Duration::from_secs(365 * 24 * 60 * 60));
        tokio::pin!(post_exit_sleep);

        loop {
            tokio::select! {
                _ = &mut wall_clock => {
                    let _ = killer.kill();
                    return Err(BifrostError::Network(format!(
                        "shell.exec PTY wall-clock timeout after {} ms (policy '{}'){}",
                        timeout_ms,
                        policy.policy_id,
                        timeout_policy_note(timeouts)
                    )));
                }
                _ = &mut policy_wall_clock => {
                    let _ = killer.kill();
                    let policy_ms = policy.max_wall_clock_ms.unwrap_or(0);
                    return Err(BifrostError::Network(format!(
                        "shell.exec PTY exceeded policy max_wall_clock_ms = {} ms (policy '{}'){}",
                        policy_ms,
                        policy.policy_id,
                        timeout_policy_note(timeouts)
                    )));
                }
                _ = &mut idle_sleep => {
                    let _ = killer.kill();
                    return Err(BifrostError::Network(format!(
                        "shell.exec PTY idle timeout after {} ms of no output (policy '{}')",
                        idle_timeout_ms, policy.policy_id
                    )));
                }
                _ = heartbeat.tick() => {}
                wait_result = &mut wait_task, if exit_status.is_none() => {
                    let status = wait_result
                        .map_err(|e| BifrostError::Network(format!("wait shell.exec PTY task failed: {e}")))?
                        .map_err(|e| BifrostError::Network(format!("wait shell.exec PTY failed: {e}")))?;
                    exit_status = Some(status);
                    post_exit_sleep.as_mut().reset(
                        tokio::time::Instant::now()
                            + Duration::from_millis(PTY_POST_EXIT_DRAIN_MS),
                    );
                    if !output_open {
                        break;
                    }
                }
                _ = &mut post_exit_sleep, if exit_status.is_some() => {
                    break;
                }
                chunk = output_rx.recv(), if output_open => {
                    match chunk {
                        Some(chunk) => {
                            idle_deadline = tokio::time::Instant::now()
                                + Duration::from_millis(idle_timeout_ms);
                            idle_sleep.as_mut().reset(idle_deadline);
                            if exit_status.is_some() {
                                post_exit_sleep.as_mut().reset(
                                    tokio::time::Instant::now()
                                        + Duration::from_millis(PTY_POST_EXIT_DRAIN_MS),
                                );
                            }
                            stdout_total_bytes += chunk.len() as u64;
                            stdout_hasher.update(&chunk);
                            if let Some(cap) = policy.max_output_bytes_total {
                                if stdout_total_bytes > cap {
                                    let _ = killer.kill();
                                    return Err(BifrostError::Network(format!(
                                        "shell.exec PTY exceeded policy max_output_bytes_total = {} bytes (policy '{}')",
                                        cap, policy.policy_id
                                    )));
                                }
                            }
                            append_truncated_bytes(
                                &mut stdout_preview,
                                &chunk,
                                policy.max_output_bytes,
                            );
                            on_stdout(chunk).await?;
                        }
                        None => {
                            output_open = false;
                            if exit_status.is_some() {
                                break;
                            }
                        }
                    }
                }
            }
        }

        let status =
            exit_status.unwrap_or_else(|| portable_pty::ExitStatus::with_signal("unknown"));
        let stdout = String::from_utf8_lossy(&stdout_preview).into_owned();
        let stdout_sha256_full = if stdout_total_bytes > 0 {
            let digest = stdout_hasher.finish();
            let mut out = String::with_capacity(64);
            for b in digest.as_ref() {
                out.push_str(&format!("{b:02x}"));
            }
            Some(out)
        } else {
            None
        };
        let stdout_truncated = (stdout_total_bytes as usize) > stdout_preview.len();
        Ok(RemoteInvokeResponse {
            exit_code: status.exit_code() as i32,
            stdout: (!stdout.is_empty()).then_some(stdout.clone()),
            stderr: None,
            stdout_digest: (!stdout.is_empty()).then(|| sha1_hex(&stdout)),
            stderr_digest: None,
            duration_ms: start.elapsed().as_millis() as u64,
            stdout_total_bytes: (stdout_total_bytes > 0).then_some(stdout_total_bytes),
            stderr_total_bytes: None,
            stdout_sha256_full,
            stderr_sha256_full: None,
            stdout_truncated: Some(stdout_truncated),
            stderr_truncated: Some(false),
        })
    }
}
