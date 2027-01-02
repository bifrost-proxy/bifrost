use super::*;

pub(super) fn worker_inherited_environment() -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    std::env::vars_os()
        .filter(|(key, _)| {
            let key = key.to_string_lossy();
            worker_environment_key_allowed(&key)
        })
        .collect()
}

pub(super) fn worker_environment_key_allowed(key: &str) -> bool {
    #[cfg(windows)]
    {
        WORKER_ENV_ALLOWLIST
            .iter()
            .any(|allowed| key.eq_ignore_ascii_case(allowed))
            || key
                .get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("LC_"))
    }
    #[cfg(not(windows))]
    {
        WORKER_ENV_ALLOWLIST.contains(&key) || key.starts_with("LC_")
    }
}

pub(super) fn validate_hello(
    hello: &WorkerHello,
    spec: &WorkerSpawnSpec,
    startup_token: &str,
    pid: Option<u32>,
) -> Result<(), String> {
    if hello.protocol_version != WORKER_PROTOCOL_VERSION
        || hello.worker_kind != spec.kind
        || hello.startup_token != startup_token
        || pid.is_some_and(|pid| pid != hello.pid)
        || hello.worker_instance_id.trim().is_empty()
    {
        return Err("worker hello validation failed".to_string());
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub(super) struct WorkerProcessMetrics {
    pub(super) rss_bytes: u64,
    pub(super) virtual_memory_bytes: u64,
    pub(super) cpu_usage_percent: f32,
    pub(super) open_file_descriptors: Option<usize>,
}

pub(super) fn process_metrics(pid: u32) -> Option<WorkerProcessMetrics> {
    let pid_value = Pid::from_u32(pid);
    let mut guard = WORKER_PROCESS_SYSTEM.lock();
    let system = guard.as_mut()?;
    system.refresh_processes(ProcessesToUpdate::Some(&[pid_value]), true);
    let process = system.process(pid_value)?;
    Some(WorkerProcessMetrics {
        rss_bytes: process.memory(),
        virtual_memory_bytes: process.virtual_memory(),
        cpu_usage_percent: process.cpu_usage(),
        open_file_descriptors: open_file_descriptor_count(pid),
    })
}

#[cfg(target_os = "linux")]
fn open_file_descriptor_count(pid: u32) -> Option<usize> {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()
        .map(|entries| entries.filter_map(Result::ok).count())
}

#[cfg(not(target_os = "linux"))]
fn open_file_descriptor_count(_: u32) -> Option<usize> {
    None
}

pub(super) fn spawn_stderr_logger(stderr: ChildStderr, path: PathBuf) {
    tokio::spawn(async move {
        if let Err(error) = run_stderr_logger(stderr, &path, WORKER_STDERR_MAX_BYTES).await {
            warn!(path = %path.display(), error, "worker stderr logger stopped");
        }
    });
}

async fn run_stderr_logger(
    mut stderr: ChildStderr,
    path: &Path,
    max_bytes: u64,
) -> Result<(), String> {
    let (mut file, mut current_bytes) = open_bounded_log(path, max_bytes).await?;
    let mut buffer = vec![0u8; WORKER_STDERR_READ_BYTES];
    loop {
        let read = stderr
            .read(&mut buffer)
            .await
            .map_err(|error| format!("read worker stderr failed: {error}"))?;
        if read == 0 {
            file.flush().await.map_err(|error| error.to_string())?;
            return Ok(());
        }
        write_bounded_log_chunk(
            path,
            &mut file,
            &mut current_bytes,
            &buffer[..read],
            max_bytes,
        )
        .await?;
    }
}

pub(super) async fn open_bounded_log(
    path: &Path,
    max_bytes: u64,
) -> Result<(tokio::fs::File, u64), String> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|error| error.to_string())?;
    }
    let mut current_bytes = tokio::fs::metadata(path)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if current_bytes >= max_bytes {
        rotate_log(path).await?;
        current_bytes = 0;
    }
    let file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
        .map_err(|error| error.to_string())?;
    Ok((file, current_bytes))
}

pub(super) async fn write_bounded_log_chunk(
    path: &Path,
    file: &mut tokio::fs::File,
    current_bytes: &mut u64,
    chunk: &[u8],
    max_bytes: u64,
) -> Result<(), String> {
    if max_bytes == 0 {
        return Ok(());
    }
    if current_bytes.saturating_add(chunk.len() as u64) > max_bytes {
        file.flush().await.map_err(|error| error.to_string())?;
        rotate_log(path).await?;
        *file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .await
            .map_err(|error| error.to_string())?;
        *current_bytes = 0;
    }
    let retained = if chunk.len() as u64 > max_bytes {
        &chunk[chunk.len() - max_bytes as usize..]
    } else {
        chunk
    };
    file.write_all(retained)
        .await
        .map_err(|error| error.to_string())?;
    *current_bytes = current_bytes.saturating_add(retained.len() as u64);
    Ok(())
}

pub(super) async fn rotate_log(path: &Path) -> Result<(), String> {
    let rotated = path.with_extension("log.1");
    match tokio::fs::remove_file(&rotated).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    match tokio::fs::rename(path, &rotated).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(unix)]
pub(super) fn configure_process_group(command: &mut Command) {
    command.process_group(0);
}
#[cfg(windows)]
pub(super) fn configure_process_group(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x0000_0200);
}
#[cfg(not(any(unix, windows)))]
pub(super) fn configure_process_group(_: &mut Command) {}

#[cfg(unix)]
pub(super) async fn terminate_child_tree(child: &mut Child) {
    if let Some(pid) = child.id() {
        if let Ok(pid) = i32::try_from(pid) {
            let process_group = nix::unistd::Pid::from_raw(pid);
            let _ = nix::sys::signal::killpg(process_group, nix::sys::signal::Signal::SIGTERM);
            tokio::time::sleep(Duration::from_millis(250)).await;
            if child.try_wait().ok().flatten().is_none() {
                let _ = nix::sys::signal::killpg(process_group, nix::sys::signal::Signal::SIGKILL);
            }
        }
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}
#[cfg(windows)]
pub(super) async fn terminate_child_tree(child: &mut Child) {
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status();
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}
#[cfg(not(any(unix, windows)))]
pub(super) async fn terminate_child_tree(child: &mut Child) {
    let _ = child.start_kill();
    let _ = child.wait().await;
}

pub(super) fn state_to_u8(state: WorkerLifecycleState) -> u8 {
    state as u8
}
pub(super) fn u8_to_state(value: u8) -> WorkerLifecycleState {
    match value {
        0 => WorkerLifecycleState::Stopped,
        1 => WorkerLifecycleState::Starting,
        2 => WorkerLifecycleState::Ready,
        3 => WorkerLifecycleState::Busy,
        4 => WorkerLifecycleState::Degraded,
        5 => WorkerLifecycleState::Stopping,
        6 => WorkerLifecycleState::Backoff,
        7 => WorkerLifecycleState::CircuitOpen,
        8 => WorkerLifecycleState::Disabled,
        _ => WorkerLifecycleState::Degraded,
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn test_shell_worker_spec(key: &str, kind: WorkerKind, tail: &str) -> WorkerSpawnSpec {
    let hello = format!(
        r#"printf '{{"type":"hello","hello":{{"protocolVersion":1,"workerKind":"{}","workerInstanceId":"fake-instance","pid":%s,"buildVersion":"test","startupToken":"%s","capabilities":[]}}}}\n' "$$" "$BIFROST_WORKER_STARTUP_TOKEN""#,
        kind.as_str()
    );
    let ready = r#"printf '{"type":"ready","worker_instance_id":"fake-instance"}\n'"#;
    let mut spec = WorkerSpawnSpec::new(
        key,
        kind,
        "/bin/sh",
        vec!["-c".to_string(), format!("{hello}; {ready}; {tail}")],
    );
    spec.startup_timeout = Duration::from_secs(2);
    spec.request_timeout = Duration::from_millis(100);
    spec.heartbeat_timeout = Duration::from_millis(300);
    spec
}
