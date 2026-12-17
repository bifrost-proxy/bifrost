use super::{
    configure_detached_daemon_environment, daemon_readiness::wait_for_detached_daemon_ready,
    detached_daemon_ready_timeout,
};
use std::path::Path;

// On macOS restart the first exec is the detached restart worker (before
// observing SystemConfiguration). Share this second, final launch with
// ordinary start: same logs, data directory, child role and readiness fence.
pub(in crate::commands) fn spawn_detached_daemon(
    mut command: std::process::Command,
    bifrost_dir: &Path,
    log_dir: &Path,
    log_retention_days: u32,
    host: &str,
    port: u16,
    admission: Option<&mut Option<u32>>,
) -> bifrost_core::Result<()> {
    use std::process::Stdio;
    std::fs::create_dir_all(bifrost_dir)?;
    let err_retention_days = std::cmp::min(log_retention_days, 7);
    if let Err(e) = bifrost_core::rotate_daemon_err_log(log_dir, err_retention_days) {
        eprintln!("Warning: Failed to rotate daemon err log: {}", e);
    }
    std::fs::create_dir_all(log_dir)?;
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("bifrost.log"))
        .map_err(|e| {
            bifrost_core::BifrostError::Config(format!("Failed to open daemon log file: {e}"))
        })?;
    let stderr = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("bifrost.err"))
        .map_err(|e| {
            bifrost_core::BifrostError::Config(format!("Failed to open daemon error log file: {e}"))
        })?;

    command
        .current_dir(bifrost_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    configure_detached_daemon_environment(&mut command, bifrost_dir);

    #[cfg(test)]
    if std::env::var_os("BIFROST_TEST_CONFIGURE_DAEMON_ONLY").is_some() {
        return Ok(());
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        // SAFETY: keep the replacement process detached like the legacy fork daemon
        // path; the pre-exec closure only calls async-signal-safe libc::setsid.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    let runtime_file = crate::process::get_runtime_file()?;
    let previous_runtime = std::fs::read(&runtime_file).ok();
    let mut child = command.spawn().map_err(bifrost_core::BifrostError::Io)?;
    // An ambiguous readiness timeout is not proof of failed exec. Let
    // restart distinguish a live child from a known pre-spawn failure.
    if let Some(pid) = admission {
        *pid = Some(child.id());
    }
    wait_for_detached_daemon_ready(
        &mut child,
        host,
        port,
        &runtime_file,
        previous_runtime.as_deref(),
        detached_daemon_ready_timeout(),
    )
}
