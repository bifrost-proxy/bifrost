//! Only the old, verified bundle's own stdio servers may be retired. A host
//! reopening the registered path after the swap is already using the new CLI.
use crate::cli::{Cli, Commands, RemoteAutomationCommands, RemoteCommands};
use clap::Parser;
use std::ffi::OsString;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Identity {
    pid: i32,
    seconds: u64,
    micros: u64,
}

impl Identity {
    fn owned(self, real: u32, effective: u32, user: u32) -> Option<Self> {
        (self.pid > 1 && self.seconds != 0 && real == user && effective == user).then_some(self)
    }

    fn revalidated(self, observed: Option<Self>) -> bool {
        observed == Some(self)
    }
}

fn mcp_command(args: &[OsString]) -> bool {
    matches!(
        Cli::try_parse_from(args).ok().and_then(|cli| cli.command),
        Some(
            Commands::Mcp(_)
                | Commands::Remote {
                    action: RemoteCommands::Automation(RemoteAutomationCommands::Mcp(_)),
                    ..
                }
        )
    )
}

#[cfg(target_os = "macos")]
pub(super) use darwin::preflight;
#[cfg(target_os = "macos")]
pub(crate) use darwin::release_retired_mcp;

#[cfg(target_os = "macos")]
mod darwin {
    use super::super::{macos_bundle_blockers, macos_independent_bundle_user, BundleProcess};
    use super::*;
    use bifrost_core::BifrostError;
    use std::ffi::CStr;
    use std::mem::{size_of, MaybeUninit};
    use std::os::unix::ffi::OsStrExt;
    use std::{
        io,
        path::{Path, PathBuf},
        thread,
        time::{Duration, Instant},
    };
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    const CLI: &str = "Contents/Resources/resources/bin/bifrost";

    fn identity(pid: u32) -> Option<Identity> {
        let pid = i32::try_from(pid).ok().filter(|pid| *pid > 1)?;
        let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: the buffer has the requested size. Only read a complete result.
        let count = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if count != size {
            return None;
        }
        // SAFETY: proc_pidinfo returned the full structure.
        let info = unsafe { info.assume_init() };
        // SAFETY: these getters take no arguments.
        let (uid, euid) = unsafe { (libc::getuid(), libc::geteuid()) };
        if uid != euid || info.pbi_pid != pid as u32 {
            return None;
        }
        Identity {
            pid,
            seconds: info.pbi_start_tvsec,
            micros: info.pbi_start_tvusec,
        }
        .owned(info.pbi_ruid, info.pbi_uid, uid)
    }

    // KERN_PROCARGS2 (and thus sysinfo.exe()) can retain the launch path
    // after a rename. proc_pidpath follows the actual executable vnode.
    fn executable(pid: u32) -> Option<PathBuf> {
        let mut buf = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: buf is writable for the specified length.
        if unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) } <= 0
        {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&buf).ok()?;
        Some(std::ffi::OsStr::from_bytes(path.to_bytes()).into())
    }

    fn server(pid: u32, expected: &Path) -> Option<Identity> {
        let token = identity(pid)?;
        if executable(pid)? != expected || expected.canonicalize().ok()? != expected {
            return None;
        }
        let mut name = [0u8; 128];
        // SAFETY: name is a writable buffer, including space for the NUL.
        let len =
            unsafe { libc::proc_name(token.pid, name.as_mut_ptr().cast(), name.len() as u32) };
        if len <= 0 || CStr::from_bytes_until_nul(&name).ok()?.to_bytes() != b"Bifrost MCP" {
            return None;
        }
        let mut system = System::new().ok()?;
        let id = Pid::from_u32(pid);
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[id]),
            true,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
        if !mcp_command(system.process(id)?.cmd())
            || executable(pid)? != expected
            || identity(pid)? != token
        {
            return None;
        }
        Some(token)
    }

    fn occupants(app: &Path, allow_shell: bool) -> Result<Vec<Identity>, BifrostError> {
        if app.is_symlink() {
            return Err(BifrostError::Config(
                "Refusing to upgrade a symlinked app bundle".into(),
            ));
        }
        // A just-spawned sidecar may not have published its process role yet.
        // Retry discovery only. Never signal an ambiguous process.
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match snapshot(app, allow_shell) {
                Err(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
                result => return result,
            }
        }
    }

    fn snapshot(app: &Path, allow_shell: bool) -> Result<Vec<Identity>, BifrostError> {
        if !app.try_exists()? {
            return Ok(vec![]);
        }
        let root = app.canonicalize()?;
        let expected = root.join(CLI);
        let mut system = System::new()
            .map_err(|e| BifrostError::Config(format!("Cannot inspect running processes: {e}")))?;
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet),
        );
        let mut processes: Vec<_> = system
            .processes()
            .values()
            .map(|p| {
                let pid = p.pid().as_u32();
                let exe = executable(pid).or_else(|| p.exe().map(Path::to_owned));
                BundleProcess {
                    pid,
                    parent: p.parent().map(|p| p.as_u32()),
                    start_time: p.start_time(),
                    independent_mcp: false,
                    executable: exe.filter(|exe| exe.starts_with(&root)),
                }
            })
            .collect();
        // Keep ancestry for all processes but only read argv inside this bundle.
        let ids: Vec<_> = processes
            .iter()
            .filter(|p| p.executable.is_some())
            .map(|p| Pid::from_u32(p.pid))
            .collect();
        if ids.is_empty() {
            return Ok(vec![]);
        }
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&ids),
            true,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
        for p in processes.iter_mut().filter(|p| p.executable.is_some()) {
            p.independent_mcp = system.process(Pid::from_u32(p.pid)).is_none_or(|observed| {
                macos_independent_bundle_user(
                    &root,
                    p.executable.as_deref(),
                    observed.name(),
                    observed.cmd(),
                )
            });
        }
        let mut unknown = Vec::new();
        let mut servers = Vec::new();
        for pid in macos_bundle_blockers(&root, std::process::id(), &processes, allow_shell) {
            match server(pid, &expected) {
                Some(token) => servers.push(token),
                None => unknown.push(pid),
            }
        }
        if !unknown.is_empty() {
            return Err(BifrostError::Config(format!(
                "Bifrost app bundle is still in use by unverified process PID(s) {unknown:?}; refusing to replace it"
            )));
        }
        Ok(servers)
    }

    pub(in crate::commands::upgrade::desktop_companion) fn preflight(
        app: &Path,
        allow_shell: bool,
    ) -> Result<(), BifrostError> {
        occupants(app, allow_shell).map(drop)
    }

    fn signal(token: Identity, expected: &Path, sig: i32) -> Result<(), BifrostError> {
        // Never carry a PID-only decision across a wait, process exit or exec.
        if !token.revalidated(server(token.pid as u32, expected)) {
            return Ok(());
        }
        // SAFETY: positive single PID, revalidated immediately before kill.
        if unsafe { libc::kill(token.pid, sig) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error.into());
            }
        }
        Ok(())
    }

    pub(crate) fn release_retired_mcp(app: &Path, allow_shell: bool) -> Result<(), BifrostError> {
        let expected = app.canonicalize()?.join(CLI);
        let servers = occupants(app, allow_shell)?;
        if servers.is_empty() {
            return Ok(());
        }
        eprintln!("Releasing {} old bundled Bifrost MCP session(s). Clients can reconnect at the installed path.", servers.len());
        for sig in [libc::SIGTERM, libc::SIGKILL] {
            for token in &servers {
                signal(*token, &expected, sig)?;
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if servers.iter().all(|token| {
                    identity(token.pid as u32) != Some(*token)
                        || executable(token.pid as u32).is_none()
                }) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            if occupants(app, allow_shell)?.is_empty() {
                return Ok(());
            }
        }
        Err(BifrostError::Config(
            "Timed out releasing old bundled MCP sessions".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escalation_requires_the_same_user_and_microsecond_birth_time() {
        let original = Identity {
            pid: 37,
            seconds: 500,
            micros: 1,
        };
        assert!(original.revalidated(original.owned(501, 501, 501)));
        assert!(!original.revalidated(original.owned(502, 501, 501)));
        assert!(!original.revalidated(original.owned(501, 0, 501)));
        assert!(!original.revalidated(Some(Identity {
            micros: 2,
            ..original
        })));
        assert!(!original.revalidated(Some(Identity {
            pid: 38,
            ..original
        })));
        assert!(!original.revalidated(None));
        assert!(Identity { pid: 1, ..original }
            .owned(501, 501, 501)
            .is_none());
        assert!(Identity {
            seconds: 0,
            ..original
        }
        .owned(501, 501, 501)
        .is_none());
    }

    #[test]
    fn only_parseable_mcp_server_commands_are_eligible() {
        for args in [
            "bifrost mcp",
            "bifrost mcp --mode repl",
            "bifrost mcp --mode=full",
            "bifrost remote mcp --local",
            "bifrost mcp --device phone",
        ] {
            assert!(
                mcp_command(&args.split_whitespace().map(Into::into).collect::<Vec<_>>()),
                "{args}"
            );
        }
        for args in [
            "",
            "bifrost",
            "bifrost mcp --mode garbage",
            "bifrost mcp --help",
            "bifrost --device mcp status",
            "bifrost install-mcp",
            "bifrost remote exec echo mcp",
        ] {
            assert!(
                !mcp_command(&args.split_whitespace().map(Into::into).collect::<Vec<_>>()),
                "{args}"
            );
        }
    }
}
