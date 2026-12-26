//! macOS restart has two existing image launches. The first must precede
//! *all* Objective-C/framework work, including the failure/recovery path.
use super::{BifrostResult, RestartOptions};
use crate::process::RuntimeInfo;
use bifrost_core::BifrostError;
use std::ffi::{OsStr, OsString};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

const WORKER: &str = "bifrost-restart-worker:";

// argv[0] only selects process geometry, not authority. The worker re-enters
// the public restart command (including desktop and data-directory checks).
// Never inherit an environment switch which could turn a later start into stop.
fn worker_name(pid: Option<u32>, runtime: Option<&RuntimeInfo>) -> String {
    format!(
        "{WORKER}{pid:?}:{:?}:{:?}",
        runtime.and_then(|r| r.started_at_ms),
        runtime.map(|r| r.port)
    )
}

fn worker_command(exe: &Path, role: &str, opts: &RestartOptions) -> Command {
    let mut command = Command::new(exe);
    command
        .arg0(role)
        .arg("restart")
        .env_remove(crate::commands::start::DESKTOP_CORE_ENV)
        .env_remove(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(port) = opts.port {
        command.arg(format!("--port={port}"));
    }
    if let Some(host) = &opts.host {
        command.arg(format!("--host={host}"));
    }
    if let Some(level) = &opts.log_level {
        command.arg(format!("--log-level={level}"));
    }
    if opts.force {
        command.arg("--force");
    }

    // Compute the bound in the original process. Do not close Command's
    // internal exec-error pipe: it must still report failed exec to the caller.
    // SAFETY: sysconf has no pointer arguments. After fork, only setsid and
    // fcntl are called; FD_CLOEXEC drops shell descriptors on successful exec.
    let max_fd = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let max_fd = if max_fd <= 0 {
        1024
    } else {
        max_fd.min(4096) as i32
    };
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            for fd in 3..max_fd {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    command
}

#[cfg(target_os = "macos")]
pub(super) fn is_worker() -> bool {
    std::env::args_os()
        .next()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(WORKER.as_bytes()))
}

#[cfg(target_os = "macos")]
pub(super) fn still_scheduled(pid: Option<u32>, runtime: Option<&RuntimeInfo>) -> bool {
    let name = std::env::args_os().next().unwrap_or_default();
    !name.as_encoded_bytes().starts_with(WORKER.as_bytes())
        || name == OsStr::new(&worker_name(pid, runtime))
}

fn check_destination(opts: &RestartOptions, current_port: Option<u16>) -> BifrostResult<()> {
    if let Some(port) = opts.port.filter(|port| Some(*port) != current_port) {
        if !crate::process::wait_for_port_released(port, std::time::Duration::from_millis(250)) {
            return Err(BifrostError::Network(format!(
                "Restart destination port {port} is occupied; leaving both processes unchanged"
            )));
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn detach_or_run(
    opts: &RestartOptions,
    pid: Option<u32>,
    runtime: Option<&RuntimeInfo>,
) -> BifrostResult<Option<u32>> {
    check_destination(opts, runtime.map(|old| old.port))?;
    let exe = std::env::current_exe()?;
    let role = worker_name(pid, runtime);
    if is_worker() {
        if !still_scheduled(pid, runtime) {
            return Err(BifrostError::Config(
                "Restart superseded before worker admission".into(),
            ));
        }
        super::orphan_log(
            &super::orphan_log_path(),
            "macOS restart worker entered after exec",
        );
        super::run_orphan_work(super::ForwardedRestart {
            self_exe: exe,
            port: opts.port,
            host: opts.host.clone(),
            log_level: opts.log_level.clone(),
            force: opts.force,
        });
        return Ok(None);
    }

    // No sudo, helper or privilege transition. A failed spawn/exec returns
    // before the old daemon has been signalled or any handoff marker written.
    let pid = worker_command(&exe, &role, opts)
        .env("BIFROST_DATA_DIR", crate::config::get_bifrost_dir()?)
        .spawn()?
        .id();
    Ok(Some(pid))
}

fn replacement_command(
    argv: &[OsString],
    revision: u64,
    preserved_env: &std::collections::BTreeMap<String, String>,
) -> BifrostResult<(Command, String, u16, u32)> {
    use crate::cli::{Cli, Commands};
    use clap::Parser;

    let parsed = Cli::try_parse_from(argv)
        .map_err(|_| BifrostError::Config("Invalid restart launch arguments".into()))?;
    let Some(Commands::Start(start_args)) = parsed.command else {
        return Err(BifrostError::Config(
            "Expected daemon start for restart".into(),
        ));
    };
    if !start_args.daemon || start_args.yes {
        return Err(BifrostError::Config(
            "Expected daemon start for restart".into(),
        ));
    }
    let host = start_args.host;
    let port = start_args.port;
    let mut command = Command::new(&argv[0]);
    crate::process::apply_preserved_runtime_env(&mut command, preserved_env);
    command
        .args(&argv[1..])
        .env_remove(crate::commands::start::DESKTOP_CORE_ENV)
        .env_remove(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV)
        .env(
            "BIFROST_SYSTEM_PROXY_INTENT_REVISION_INTERNAL",
            revision.to_string(),
        );
    Ok((
        command,
        host.unwrap_or(parsed.host),
        port.unwrap_or(parsed.port),
        parsed.log_retention_days,
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn start_replacement(
    argv: &[OsString],
    revision: u64,
    preserved_env: &std::collections::BTreeMap<String, String>,
    admitted: &mut Option<u32>,
    handoff: &super::super::system_proxy::RestartHandoff,
) -> BifrostResult<()> {
    let data_dir = crate::config::get_bifrost_dir()?;
    let (mut command, host, port, retention) = replacement_command(argv, revision, preserved_env)?;
    command.arg0(handoff.child_role());
    super::super::start::spawn_detached_daemon(
        command,
        &data_dir,
        &data_dir.join("logs"),
        retention,
        &host,
        port,
        Some(admitted),
    )
}

pub(super) fn replacement_may_be_live(admitted: Option<u32>) -> bool {
    use crate::process::{inspect_process_identity, ProcessIdentityStatus};
    admitted.is_some_and(|pid| {
        !matches!(
            inspect_process_identity(pid, None),
            ProcessIdentityStatus::Exited
        )
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn timeout_with_live_or_unknown_child_is_not_an_abort() {
        assert!(super::replacement_may_be_live(Some(std::process::id())));
        assert!(super::replacement_may_be_live(Some(0)));
        assert!(!super::replacement_may_be_live(None));
    }
    use super::*;

    #[test]
    fn force_is_not_permission_to_replace_an_unrelated_listener() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let options = RestartOptions {
            port: Some(port),
            force: true,
            ..RestartOptions::default()
        };
        assert!(check_destination(&options, None).is_err());
        assert!(check_destination(&options, Some(port)).is_ok());
        assert!(check_destination(&RestartOptions::default(), None).is_ok());
        assert_eq!(listener.local_addr().unwrap().port(), port);
    }

    #[test]
    fn detached_worker_forwards_only_restart_and_exec_failure_is_synchronous() {
        let role = worker_name(Some(123), None);
        let opts = RestartOptions {
            port: Some(18222),
            host: Some("127.0.0.1".into()),
            log_level: Some("debug".into()),
            force: true,
        };
        let mut command = worker_command(Path::new("/no-such-bifrost-executable"), &role, &opts);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "restart",
                "--port=18222",
                "--host=127.0.0.1",
                "--log-level=debug",
                "--force"
            ]
        );
        assert!(command.get_envs().any(|(key, val)| {
            key == OsStr::new(crate::commands::start::DESKTOP_CORE_ENV) && val.is_none()
        }));
        assert!(command.get_envs().any(|(key, val)| {
            key == OsStr::new(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV) && val.is_none()
        }));
        assert_eq!(
            command.spawn().unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(worker_command(
            Path::new("/usr/bin/true"),
            &role,
            &RestartOptions::default()
        )
        .status()
        .unwrap()
        .success());
    }

    #[test]
    fn replacement_keeps_intent_revision_and_uses_normal_start_defaults() {
        let mut argv: Vec<OsString> = [
            "bifrost",
            "start",
            "--daemon",
            "--skip-cert-check",
            "--port",
            "11444",
            "--no-system-proxy",
            "--proxy-bypass",
            "",
        ]
        .map(Into::into)
        .to_vec();
        let empty = std::collections::BTreeMap::new();
        let preserved = std::collections::BTreeMap::from([(
            "BIFROST_HYSTERIA2_LISTEN".to_string(),
            "0.0.0.0:8445".to_string(),
        )]);
        let (cmd, host, port, retention) = replacement_command(&argv, 69, &preserved).unwrap();
        assert_eq!((host.as_str(), port, retention), ("0.0.0.0", 11444, 7));
        assert!(cmd.get_args().eq(argv[1..].iter()));
        assert!(cmd.get_envs().any(|(key, val)| key
            == "BIFROST_SYSTEM_PROXY_INTENT_REVISION_INTERNAL"
            && val == Some(OsStr::new("69"))));
        assert!(cmd
            .get_envs()
            .any(|(key, val)| key == "BIFROST_HYSTERIA2_LISTEN"
                && val == Some(OsStr::new("0.0.0.0:8445"))));
        assert!(cmd.get_envs().any(|(key, val)| {
            key == OsStr::new(crate::commands::start::DESKTOP_CORE_ENV) && val.is_none()
        }));
        assert!(cmd.get_envs().any(|(key, val)| {
            key == OsStr::new(crate::commands::start::DESKTOP_STARTUP_SESSION_ENV) && val.is_none()
        }));
        argv.extend(["--host".into(), "127.0.0.1".into()]);
        assert_eq!(
            replacement_command(&argv, 1, &empty).unwrap().1,
            "127.0.0.1"
        );
        argv.push("--yes".into());
        assert!(replacement_command(&argv, 1, &empty).is_err());
        assert!(replacement_command(&["bifrost".into(), "restart".into()], 1, &empty).is_err());
        assert!(replacement_command(&["bifrost".into(), "invalid".into()], 1, &empty).is_err());
    }
}
