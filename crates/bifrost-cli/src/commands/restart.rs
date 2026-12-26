//! `bifrost restart` — v3: fork-orphan-and-return, remote-invoke safe.
//!
//! # Design
//!
//! On macOS, running SystemConfiguration in a fork child before exec can
//! abort the process in Objective-C initialization. Reorder the existing two
//! launches: first exec the detached restart worker, then spawn the detached
//! start child directly via the normal launcher. This covers snapshot and
//! abort cleanup alike. Only other Unix targets use the fork sequence below.
//!
//! The one-and-only responsibility of `run_restart` running in the caller's
//! shell.exec-attached process is:
//!
//!   "fork a fully-detached orphan, wait until it has escaped our process
//!    group, print a one-line 'scheduled' confirmation, and return 0."
//!
//! It **must not** stop the running daemon itself — the moment the daemon
//! dies, the shell.exec pipe collapses and our process is reaped by SIGPIPE /
//! SIGTERM before we can print anything. All dangerous work (stop, wait for
//! port release, spawn new daemon) happens in the orphan.
//!
//! ## Teardown-safety: double-fork + pgroup detach + synchronization
//!
//! 1. Parent opens a pipe `(rd, wr)` with CLOEXEC **off** so it survives fork.
//! 2. Parent `fork()`s child **A**.
//! 3. **A** calls `setsid()` (leaves caller's session + process group), then
//!    `fork()`s child **B** (the orphan), then `_exit(0)`. B becomes a
//!    grandchild whose parent is already gone: it is reparented to PID 1 and
//!    is guaranteed immune to any pgroup-wide signal the parent's shell.exec
//!    may fire on teardown.
//! 4. **B** (orphan):
//!    - Closes all inherited fds >= 3 except `wr` (best-effort loop up to
//!      RLIMIT_NOFILE or 1024).
//!    - Opens `/dev/null` and `dup2`s it onto stdin / stdout / stderr so it
//!      does not keep the shell.exec pipe alive.
//!    - Writes 1 sync byte to `wr` and closes `wr`.
//!    - Forks **once more** into a true worker process and `_exit`s, just to
//!      double-confirm it is reparented and free of any residual controlling
//!      terminal.
//!    - The final worker calls into `run_orphan_work(...)` which opens
//!      `restart.log`, snapshots state, runs `run_stop`, polls for port
//!      release, then `execvp`s `bifrost start --daemon --yes` with the
//!      forwarded args.
//! 5. Parent: blocks on `read(rd, 1)` with a short timeout (500 ms). The byte
//!    arrives AFTER A's `setsid()` (A is already gone) AND AFTER B closed the
//!    writable fd's copy — i.e. after B has escaped our pgroup and cleaned up
//!    its stdio. Parent then `waitpid(A, 0)` to reap A, prints the
//!    "Restart scheduled" confirmation, and returns `Ok(())`.
//!
//! Caller (e.g. remote shell.exec) sees exit 0 and a one-line message. The
//! grant stays alive. The old daemon will be stopped by the orphan a moment
//! later; the caller can poll `bifrost remote conn status` to observe the new pid.
//!
//! ## Port release guarantee
//!
//! The orphan will not `execvp` `bifrost start --daemon` until it verifies
//! the old daemon's TCP listener on `(host, port)` is fully released. We
//! probe by attempting to `TcpListener::bind(0.0.0.0:port)` AND
//! `TcpListener::bind(127.0.0.1:port)` (both must succeed) with 100 ms
//! backoff, up to `PORT_RELEASE_TIMEOUT_SECS` (default 10 s). This avoids the
//! `EADDRINUSE` race where the old socket is still in FIN_WAIT-2 / TIME_WAIT.
//!
//! ## Platform support
//!
//! Unix only. On non-Unix we return an explicit "not supported" error.

use bifrost_core::Result as BifrostResult;

#[cfg(unix)]
use crate::process::{
    capture_runtime_system_proxy_snapshot, is_process_running, read_pid, read_runtime_info,
    runtime_system_proxy_host, wait_for_port_released,
};

#[cfg(all(unix, not(target_os = "macos")))]
use crate::process::recover_bifrost_runtime;
#[cfg(all(unix, any(test, not(target_os = "macos"))))]
use crate::process::write_runtime_info;

#[cfg(unix)]
const ORPHAN_STARTUP_GRACE_MS: u64 = 200;
#[cfg(unix)]
const PORT_RELEASE_TIMEOUT_SECS: u64 = 10;
#[cfg(all(unix, not(target_os = "macos")))]
const PARENT_SYNC_READ_TIMEOUT_MS: u64 = 500;
#[cfg(unix)]
const DEFAULT_PORT_FALLBACK: u16 = 9900;

#[derive(Debug, Default, Clone)]
pub struct RestartOptions {
    pub port: Option<u16>,
    pub host: Option<String>,
    pub log_level: Option<String>,
    pub force: bool,
}

pub fn run_restart(opts: RestartOptions) -> BifrostResult<()> {
    super::stop::reject_live_desktop_owned_runtime()?;
    #[cfg(unix)]
    {
        let requested_port = opts.port.unwrap_or(DEFAULT_PORT_FALLBACK);
        #[cfg(target_os = "macos")]
        let repair = !macos::is_worker();
        #[cfg(not(target_os = "macos"))]
        let repair = true;
        if crate::process::resolve_bifrost_runtime(requested_port, repair).is_none() {
            if let Some(runtime) = crate::process::discover_any_bifrost_runtime(requested_port) {
                return Err(bifrost_core::BifrostError::Config(format!(
                    "Port {} is serving Bifrost PID {} from a different data directory (or an older markerless runtime). Refusing to restart it.",
                    runtime.port, runtime.pid
                )));
            }
        }
    }

    #[cfg(not(unix))]
    {
        let RestartOptions {
            port,
            host,
            log_level,
            force,
        } = opts;
        let _ = (port, host, log_level, force);
        Err(bifrost_core::BifrostError::Config(
            "bifrost restart is not supported on this platform yet. \
             Please run `bifrost stop` followed by `bifrost start --daemon` manually."
                .to_string(),
        ))
    }

    #[cfg(unix)]
    {
        run_restart_unix(opts)
    }
}

#[cfg(any(target_os = "macos", all(unix, test)))]
mod macos;

#[cfg(unix)]
fn run_restart_unix(opts: RestartOptions) -> BifrostResult<()> {
    // Snapshot old daemon state for logging. The orphan will re-read
    // independently; this is only for our "Restart scheduled" confirmation.
    let old_pid = read_pid();
    let old_runtime = read_runtime_info();
    let old_port = old_runtime.as_ref().map(|r| r.port);

    if let Some(service_manager) = old_pid
        .filter(|pid| is_process_running(*pid))
        .and_then(|pid| crate::process::resolve_pid_service_manager(pid, old_runtime.as_ref()))
    {
        return restart_supervised_runtime(
            &service_manager,
            &opts,
            crate::process::restart_systemd_service,
        );
    }

    // Fail closed synchronously before scheduling an orphan restart if the live
    // runtime relies on env-configured listeners whose startup env cannot be
    // recovered.
    if let Ok(data_dir) = crate::config::get_bifrost_dir() {
        crate::process::load_preserved_runtime_env_for_restart(&data_dir, old_runtime.as_ref())?;
    }

    #[cfg(target_os = "macos")]
    let orphan_pid = match macos::detach_or_run(&opts, old_pid, old_runtime.as_ref())? {
        Some(pid) => pid,
        None => return Ok(()),
    };
    #[cfg(not(target_os = "macos"))]
    let orphan_pid = spawn_orphan_and_return(&opts)?;

    let version = option_env!("CARGO_PKG_VERSION").unwrap_or("unknown");
    match (old_pid, old_port) {
        (Some(op), Some(p)) => println!(
            "Restart scheduled. old_pid={} old_port={} orphan_pid={} version={}. \
             The orphan will stop the old daemon and bring up a fresh one. \
             Poll `bifrost status` or the pidfile to confirm.",
            op, p, orphan_pid, version
        ),
        (Some(op), None) => println!(
            "Restart scheduled. old_pid={} orphan_pid={} version={}. \
             The orphan will stop the old daemon and bring up a fresh one.",
            op, orphan_pid, version
        ),
        _ => println!(
            "Restart scheduled (no running daemon detected). orphan_pid={} version={}. \
             The orphan will bring up a fresh daemon.",
            orphan_pid, version
        ),
    }

    Ok(())
}

#[cfg(unix)]
fn restart_supervised_runtime(
    service_manager: &crate::process::RuntimeServiceManager,
    opts: &RestartOptions,
    restart_service: impl FnOnce(&crate::process::RuntimeServiceManager) -> BifrostResult<()>,
) -> BifrostResult<()> {
    if opts.port.is_some() || opts.host.is_some() || opts.log_level.is_some() {
        eprintln!(
            "Note: {} is managed by systemd; its unit file controls --port/--host/--log-level and EnvironmentFile settings.",
            service_manager.unit_display()
        );
    }
    restart_service(service_manager)?;
    println!(
        "Restarted systemd service {}.",
        service_manager.unit_display()
    );
    Ok(())
}

/// Fork a detached orphan process and return its pid. The parent returns as
/// soon as the orphan has confirmed (via sync pipe) it has left the caller's
/// process group.
#[cfg(all(unix, not(target_os = "macos")))]
fn spawn_orphan_and_return(opts: &RestartOptions) -> BifrostResult<u32> {
    use nix::sys::wait::{waitpid, WaitPidFlag};
    use nix::unistd::{fork, pipe, ForkResult};
    use std::os::unix::io::{FromRawFd, IntoRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    let self_exe = std::env::current_exe().map_err(|e| {
        bifrost_core::BifrostError::Config(format!(
            "restart: unable to resolve current executable path: {}",
            e
        ))
    })?;

    // Package restart options into a struct that the orphan worker will own
    // after fork. No env vars / no re-exec of self are involved — we just
    // fork, hand the struct to run_orphan_work, then execvp `bifrost start`.
    let forwarded = ForwardedRestart {
        self_exe: self_exe.clone(),
        port: opts.port,
        host: opts.host.clone(),
        log_level: opts.log_level.clone(),
        force: opts.force,
    };

    // Sync pipe: orphan will write 1 byte AFTER it has setsid + closed stdio.
    //
    // We convert both ends into *raw* fds immediately. OwnedFd's Drop would
    // otherwise run on both sides of every fork() and silently double-close
    // the shared fd-table entries. With raw fds, each side closes exactly
    // the fd it owns via libc::close and we keep the whole handoff
    // async-signal-safe.
    let (rd_owned, wr_owned) = pipe().map_err(|e| {
        bifrost_core::BifrostError::Config(format!("restart: pipe() failed: {}", e))
    })?;
    let rd_raw = rd_owned.into_raw_fd();
    let wr_raw = wr_owned.into_raw_fd();

    // SAFETY: between fork() and execvp/closure we only call async-signal-
    // safe operations (setsid, fork, libc::dup2, libc::close, libc::open
    // /dev/null, libc::write, _exit). No Rust Drop impls are run in the
    // child post-fork because we only handle raw fds.
    match unsafe { fork() } {
        Ok(ForkResult::Parent { child: child_a }) => {
            // Parent only reads: close wr_raw and rebuild rd_raw into an
            // OwnedFd for RAII close on function return.
            unsafe { libc::close(wr_raw) };
            // SAFETY: rd_raw came straight out of our own into_raw_fd() on
            // an OwnedFd we just created; nobody else has a reference to it.
            let rd_fd: OwnedFd = unsafe { OwnedFd::from_raw_fd(rd_raw) };

            // Read 1 byte with a timeout so we don't hang if the child dies
            // before writing.
            let got_sync =
                read_byte_with_timeout(&rd_fd, Duration::from_millis(PARENT_SYNC_READ_TIMEOUT_MS));

            // Reap A (it _exit(0)s after forking the orphan). Non-blocking
            // first, then a short blocking wait.
            let deadline = Instant::now() + Duration::from_millis(300);
            while let Ok(nix::sys::wait::WaitStatus::StillAlive) =
                waitpid(Some(child_a), Some(WaitPidFlag::WNOHANG))
            {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }

            // If we never got the sync byte, warn but still return success:
            // the orphan may still be alive (race where it exec'd the new
            // daemon before writing the byte is not possible because we write
            // before exec, but write could have been interrupted). Caller is
            // responsible for polling.
            if !got_sync {
                eprintln!(
                    "restart: warning — did not receive orphan sync-byte within {} ms. \
                     The orphan may still be running; check {}.",
                    PARENT_SYNC_READ_TIMEOUT_MS,
                    orphan_log_path().display()
                );
            }

            Ok(child_a.as_raw() as u32)
        }

        Ok(ForkResult::Child) => {
            // ==== Intermediate child A ====
            // A has no business with the read end — close it immediately
            // so only the orphan B (which inherits wr_raw) can keep the
            // pipe alive.
            unsafe { libc::close(rd_raw) };

            // Leave parent's session / pgroup before forking B.
            let _ = nix::unistd::setsid();

            // Fork B (true orphan).
            match unsafe { fork() } {
                Ok(ForkResult::Parent { child: _orphan_b }) => {
                    // A exits right away. B is reparented to PID 1. Closing
                    // wr_raw in A is important: otherwise the parent would
                    // block on read() until A itself exits, racing the
                    // waitpid loop below and making `got_sync` flap.
                    unsafe { libc::close(wr_raw) };
                    unsafe { libc::_exit(0) };
                }
                Ok(ForkResult::Child) => {
                    // ==== Orphan B ====
                    // Close every inherited fd >= 3 except wr_raw.
                    close_fds_except(wr_raw);

                    // Reopen stdio on /dev/null.
                    redirect_stdio_to_devnull();

                    // Signal parent that we have escaped the pgroup and
                    // cleaned stdio. Use libc::write (async-signal-safe)
                    // instead of going through nix::unistd::write, which
                    // borrows an OwnedFd we'd rather not construct here.
                    let sync_byte: [u8; 1] = *b"K";
                    unsafe {
                        libc::write(wr_raw, sync_byte.as_ptr() as *const _, 1);
                        libc::close(wr_raw);
                    }

                    // One more fork to fully divorce from any terminal
                    // session residue. The intermediate B exits; C does the
                    // real work.
                    match unsafe { fork() } {
                        Ok(ForkResult::Parent { .. }) => unsafe { libc::_exit(0) },
                        Ok(ForkResult::Child) => {
                            run_orphan_work(forwarded);
                            unsafe { libc::_exit(0) };
                        }
                        Err(_) => {
                            // Couldn't fork again; do the work inline.
                            run_orphan_work(forwarded);
                            unsafe { libc::_exit(0) };
                        }
                    }
                }
                Err(_) => unsafe { libc::_exit(1) },
            }
        }

        Err(e) => Err(bifrost_core::BifrostError::Config(format!(
            "restart: fork() failed: {}",
            e
        ))),
    }
}

/// Orphan worker: stop old daemon, wait for port release, execvp new daemon.
///
/// Invariants when called:
/// - We are in a brand-new session (setsid'd).
/// - Our stdio is /dev/null.
/// - We have no controlling terminal.
/// - Parent shell.exec chain has long since torn down; we are owned by PID 1.
#[cfg(unix)]
fn run_orphan_work(forwarded: ForwardedRestart) {
    run_orphan_work_with_proxy_snapshot(forwarded, capture_runtime_system_proxy_snapshot);
}

#[cfg(unix)]
fn run_orphan_work_with_proxy_snapshot(
    forwarded: ForwardedRestart,
    capture_proxy_snapshot: impl FnOnce(
        Option<&crate::process::RuntimeInfo>,
    ) -> Option<crate::process::RuntimeSystemProxySnapshot>,
) {
    use std::time::Duration;

    let log = orphan_log_path();
    orphan_log(&log, "orphan started");

    // Short grace: let parent's stdout/stderr drain, shell.exec close pipe
    // cleanly. Not strictly required for correctness (we're already detached)
    // but gives the caller a clean exit.
    std::thread::sleep(Duration::from_millis(ORPHAN_STARTUP_GRACE_MS));

    #[cfg(not(target_os = "macos"))]
    let _ = recover_bifrost_runtime(forwarded.port.unwrap_or(DEFAULT_PORT_FALLBACK));

    // Snapshot old port.
    let old_pid = read_pid();
    let old_runtime = read_runtime_info();
    #[cfg(target_os = "macos")]
    if !macos::still_scheduled(old_pid, old_runtime.as_ref()) {
        orphan_log(
            &log,
            "restart superseded before snapshot; leaving runtime unchanged",
        );
        return;
    }
    #[cfg(target_os = "macos")]
    let handoff = match crate::config::get_bifrost_dir().and_then(|directory| {
        super::system_proxy::RestartHandoff::capture(directory, old_runtime.as_ref())
    }) {
        Ok(handoff) => handoff,
        Err(error) => {
            orphan_log(
                &log,
                &format!("restart ownership unavailable before stop: {error}"),
            );
            return;
        }
    };
    let system_proxy_snapshot = capture_proxy_snapshot(old_runtime.as_ref());
    let (system_proxy_desired, system_proxy_intent_revision) =
        match crate::config::get_bifrost_dir()
            .and_then(|dir| bifrost_storage::read_persisted_system_proxy_config(&dir))
        {
            Ok(config) => (
                crate::process::resolve_runtime_system_proxy_intent(old_runtime.as_ref(), &config),
                config.intent_revision,
            ),
            Err(error) => {
                orphan_log(
                    &log,
                    &format!(
                    "cannot read durable system proxy intent; leaving runtime unchanged: {error}"
                ),
                );
                return;
            }
        };
    let preserved_env = match crate::config::get_bifrost_dir().and_then(|dir| {
        crate::process::load_preserved_runtime_env_for_restart(&dir, old_runtime.as_ref())
    }) {
        Ok(env) => env,
        Err(error) => {
            orphan_log(
                &log,
                &format!(
                    "cannot recover runtime launch environment; leaving runtime unchanged: {error}"
                ),
            );
            return;
        }
    };
    let old_port = old_runtime
        .as_ref()
        .map(|r| r.port)
        .or(forwarded.port)
        .unwrap_or(DEFAULT_PORT_FALLBACK);

    orphan_log(
        &log,
        &format!("snapshot: old_pid={:?} old_port={}", old_pid, old_port),
    );

    let abort = |reason: &str| {
        #[cfg(target_os = "macos")]
        {
            orphan_log(&log, &format!("aborting restart handoff: {reason}"));
            match handoff.abort() {
                Ok(true) => orphan_log(&log, "generation-fenced restart cleanup finished"),
                Ok(false) => orphan_log(&log, &format!("restart cleanup not owned: preserved_system_proxy={} old_runtime_still_alive={}", system_proxy_snapshot.is_some(), old_pid.is_some_and(is_process_running))),
                Err(error) => orphan_log(&log, &format!("restart cleanup remains incomplete: {error}")),
            }
        }
        #[cfg(not(target_os = "macos"))]
        abort_restart_handoff(&log, reason, old_pid, system_proxy_snapshot.is_some());
    };
    // Stop.
    match old_pid {
        Some(pid) if is_process_running(pid) => {
            #[cfg(target_os = "macos")]
            let stopped = super::stop::stop_for_scheduled_restart(old_port, &|dir, pid| {
                handoff.reserve(dir, pid)?;
                handoff.stop_reserved(pid)
            });
            #[cfg(not(target_os = "macos"))]
            let stopped = super::stop::run_stop_for_restart_on_port(old_port);
            match stopped {
                Ok(()) => orphan_log(&log, "run_stop ok"),
                Err(e) => {
                    orphan_log(&log, &format!("run_stop failed: {}", e));
                    // Force may relax the port wait, never macOS identity/authorization.
                    if cfg!(target_os = "macos") || !forwarded.force {
                        abort("stop failed before restart handoff");
                        return;
                    }
                    orphan_log(
                        &log,
                        "run_stop failed but --force was requested; continuing with restart handoff",
                    );
                }
            }
        }
        _ => {
            #[cfg(target_os = "macos")]
            if let Some(old) = old_runtime.as_ref() {
                if let Err(error) = handoff.reserve_exited(old.pid) {
                    orphan_log(&log, &format!("old runtime not safely retired: {error}"));
                    return;
                }
            }
            orphan_log(&log, "no live old daemon; skipping stop");
        }
    }

    // Wait for port release (both 0.0.0.0 and 127.0.0.1 must be bindable).
    let port_free =
        wait_for_port_released(old_port, Duration::from_secs(PORT_RELEASE_TIMEOUT_SECS));
    orphan_log(
        &log,
        &format!("port {} free={} after wait", old_port, port_free),
    );

    // P2-2: do NOT execvp the new daemon if the port is still occupied after
    // the full budget. Exec'ing would just crash with EADDRINUSE and leave
    // the user with no daemon at all (we already stopped the old one).
    //
    // `--force` (set by the operator) is an explicit override: bring up the
    // new daemon anyway and let it surface the bind failure; this is mostly
    // useful for debugging or recovering from a wedged pidfile.
    if !port_free && !forwarded.force {
        orphan_log(
            &log,
            &format!(
                "CRITICAL: port {} still occupied after {}s; aborting restart                  to avoid an EADDRINUSE crash. Re-run `bifrost restart --force`                  if you want to try anyway.",
                old_port, PORT_RELEASE_TIMEOUT_SECS
            ),
        );
        abort("port did not release before restart handoff");
        return;
    }

    #[cfg(target_os = "macos")]
    {
        let admitted = match old_runtime.as_ref() {
            Some(runtime) => {
                crate::process::write_runtime_info_guarded(runtime, || handoff.can_launch())
            }
            None => handoff.can_launch(),
        };
        match admitted {
            Ok(true) => {}
            Ok(false) => {
                abort("replacement or shutdown superseded restart");
                return;
            }
            Err(error) => {
                orphan_log(&log, &format!("could not verify handoff: {error}"));
                abort("runtime marker verification failed");
                return;
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(runtime) = old_runtime.as_ref() {
        if let Err(error) = write_runtime_info(runtime) {
            orphan_log(
                &log,
                &format!("failed to preserve old runtime info before fresh start: {error}"),
            );
        }
    }
    if let (Some(runtime), Some(snapshot)) = (old_runtime.as_ref(), system_proxy_snapshot.as_ref())
    {
        let target_host = runtime_system_proxy_host(runtime.host.as_deref());
        orphan_log(
            &log,
            &format!(
                "restart handoff preserving existing system proxy for {target_host}:{}; fresh daemon will reconcile after exec (bypass={})",
                runtime.port, snapshot.bypass
            ),
        );
    }

    // Build argv for the detached start; the worker carries no implicit kill consent.
    //
    // Port resolution order: explicit --port from caller > runtime-file old
    // port > DEFAULT_PORT_FALLBACK. We only push --port once to keep the
    // argv clean (multiple --port entries would be last-wins but noisy).
    let resolved_port = forwarded.port.unwrap_or(old_port);
    let mut argv: Vec<std::ffi::OsString> = vec![
        forwarded.self_exe.as_os_str().to_os_string(),
        std::ffi::OsString::from("start"),
        std::ffi::OsString::from("--daemon"),
        std::ffi::OsString::from("--skip-cert-check"),
        std::ffi::OsString::from("--port"),
        resolved_port.to_string().into(),
    ];
    // --yes also consented to killing unrelated listeners in the ordinary
    // start command. On macOS a racing replacement/port owner is not ours.
    #[cfg(not(target_os = "macos"))]
    argv.insert(3, "--yes".into());
    if let Some(runtime) = old_runtime.as_ref() {
        crate::process::append_runtime_launch_extra_args_os(&mut argv, runtime);
    }
    let resolved_host = forwarded.host.as_deref().or_else(|| {
        old_runtime
            .as_ref()
            .and_then(|runtime| runtime.host.as_deref())
    });
    if let Some(h) = resolved_host {
        argv.push("--host".into());
        argv.push(h.into());
    }
    if let Some(socks5_port) = old_runtime.as_ref().and_then(|runtime| runtime.socks5_port) {
        argv.push("--socks5-port".into());
        argv.push(socks5_port.to_string().into());
    }
    if let Some(lvl) = forwarded.log_level.as_deref() {
        // Log level is a top-level argument, not a start subcommand argument.
        argv.insert(1, "--log-level".into());
        argv.insert(2, lvl.into());
    }
    append_system_proxy_start_args(&mut argv, &system_proxy_desired);
    orphan_log(&log, &format!("execvp argv: {:?}", argv));
    #[cfg(target_os = "macos")]
    {
        let mut admitted = None;
        match macos::start_replacement(
            &argv,
            system_proxy_intent_revision,
            &preserved_env,
            &mut admitted,
            &handoff,
        ) {
            Ok(()) => return,
            Err(error) => {
                orphan_log(&log, &format!("replacement launch failed: {error}"));
                if macos::replacement_may_be_live(admitted) {
                    orphan_log(
                        &log,
                        "replacement readiness unknown; preserving handoff, no retry",
                    );
                    return;
                }
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        crate::process::apply_preserved_runtime_env_to_current_process(&preserved_env);
        std::env::remove_var(super::start::DESKTOP_CORE_ENV);
        std::env::remove_var(super::start::DESKTOP_STARTUP_SESSION_ENV);
        std::env::set_var(
            "BIFROST_SYSTEM_PROXY_INTENT_REVISION_INTERNAL",
            system_proxy_intent_revision.to_string(),
        );

        // Convert to CStrings.
        let argv_c: Vec<std::ffi::CString> = argv
            .iter()
            .map(|s| {
                use std::os::unix::ffi::OsStrExt;
                std::ffi::CString::new(s.as_os_str().as_bytes())
                    .unwrap_or_else(|_| std::ffi::CString::new("").unwrap())
            })
            .collect();
        let argv_ref: Vec<&std::ffi::CStr> = argv_c.iter().map(|c| c.as_c_str()).collect();

        // execvp — if it returns, it failed.
        let _ = nix::unistd::execvp(argv_ref[0], &argv_ref);
    }
    orphan_log(&log, "execvp returned (failed)");
    abort("execvp failed after restart handoff");
}

#[cfg(unix)]
struct ForwardedRestart {
    self_exe: std::path::PathBuf,
    port: Option<u16>,
    host: Option<String>,
    log_level: Option<String>,
    force: bool,
}

#[cfg(all(unix, not(target_os = "macos")))]
fn close_fds_except(keep: std::os::unix::io::RawFd) {
    // Best-effort. We want to close 3..=max_fd, except `keep`.
    let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let max = if max <= 0 { 1024 } else { max as i32 };
    let max = max.min(4096); // cap to avoid pathological loops
    for fd in 3..max {
        if fd == keep {
            continue;
        }
        unsafe {
            libc::close(fd);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn redirect_stdio_to_devnull() {
    use std::os::unix::io::AsRawFd;
    if let Ok(devnull) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
    {
        let fd = devnull.as_raw_fd();
        let _ = nix::unistd::dup2(fd, 0);
        let _ = nix::unistd::dup2(fd, 1);
        let _ = nix::unistd::dup2(fd, 2);
    }
}

#[cfg(unix)]
fn append_system_proxy_start_args(argv: &mut Vec<std::ffi::OsString>, desired: &(bool, String)) {
    argv.push(
        if desired.0 {
            "--system-proxy"
        } else {
            "--no-system-proxy"
        }
        .into(),
    );
    argv.push("--proxy-bypass".into());
    argv.push(desired.1.clone().into());
}

#[cfg(all(unix, not(target_os = "macos")))]
fn abort_restart_handoff(
    log: &std::path::Path,
    reason: &str,
    old_pid: Option<u32>,
    preserved_system_proxy: bool,
) {
    orphan_log(log, &format!("aborting restart handoff: {reason}"));
    if let Ok(data_dir) = crate::config::get_bifrost_dir() {
        let _ = bifrost_core::consume_system_proxy_shutdown_mode_if(
            &data_dir,
            bifrost_core::SystemProxyShutdownMode::PreserveForRestart,
        );
        let old_runtime_still_alive = old_pid.is_some_and(is_process_running);
        if preserved_system_proxy && !old_runtime_still_alive {
            match bifrost_core::SystemProxyManager::recover_from_crash(&data_dir) {
                Ok(()) => orphan_log(log, "system proxy recovered after aborted restart handoff"),
                Err(error) => orphan_log(
                    log,
                    &format!("system proxy recovery failed after aborted restart handoff: {error}"),
                ),
            }
        } else {
            orphan_log(
                log,
                &format!(
                    "system proxy recovery skipped after aborted restart handoff: preserved_system_proxy={preserved_system_proxy} old_runtime_still_alive={old_runtime_still_alive}"
                ),
            );
        }
    }
}

#[cfg(all(unix, any(test, not(target_os = "macos"))))]
fn read_byte_with_timeout(fd: &std::os::unix::io::OwnedFd, timeout: std::time::Duration) -> bool {
    use std::os::unix::io::AsRawFd;
    use std::time::Instant;

    let raw = fd.as_raw_fd();
    let deadline = Instant::now() + timeout;

    // Set O_NONBLOCK so read doesn't block indefinitely.
    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFL, 0);
        if flags >= 0 {
            libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }

    let mut buf = [0u8; 1];
    while Instant::now() < deadline {
        let n = unsafe { libc::read(raw, buf.as_mut_ptr() as *mut _, 1) };
        if n == 1 {
            return true;
        }
        if n == 0 {
            // EOF — writer closed without writing; treat as failure.
            return false;
        }
        // EAGAIN/EWOULDBLOCK or EINTR — retry.
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

#[cfg(unix)]
fn orphan_log_path() -> std::path::PathBuf {
    crate::config::get_bifrost_dir()
        .map(|d| d.join("logs").join("restart.log"))
        .unwrap_or_else(|_| std::path::PathBuf::from("/tmp/bifrost-restart.log"))
}

#[cfg(unix)]
fn orphan_log(path: &std::path::Path, line: &str) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{}] pid={} {}", ts, std::process::id(), line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::io::{FromRawFd, OwnedFd};

    #[cfg(unix)]
    const ORPHAN_STOP_REFUSAL_CHILD_ENV: &str = "BIFROST_TEST_ORPHAN_STOP_REFUSAL_CHILD";

    #[test]
    fn restart_options_default_is_empty() {
        let o = RestartOptions::default();
        assert!(o.port.is_none());
        assert!(o.host.is_none());
        assert!(o.log_level.is_none());
        assert!(!o.force);
    }

    #[cfg(unix)]
    #[test]
    fn append_system_proxy_start_args_preserves_bypass() {
        let mut argv = vec![
            std::ffi::OsString::from("bifrost"),
            std::ffi::OsString::from("start"),
            std::ffi::OsString::from("--daemon"),
        ];
        let desired = (true, "localhost,127.0.0.1,*.local".to_string());
        append_system_proxy_start_args(&mut argv, &desired);

        assert_eq!(
            argv,
            vec![
                std::ffi::OsString::from("bifrost"),
                std::ffi::OsString::from("start"),
                std::ffi::OsString::from("--daemon"),
                std::ffi::OsString::from("--system-proxy"),
                std::ffi::OsString::from("--proxy-bypass"),
                std::ffi::OsString::from("localhost,127.0.0.1,*.local"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn append_system_proxy_start_args_preserves_disabled_intent() {
        let mut argv = Vec::new();
        append_system_proxy_start_args(&mut argv, &(false, "new-bypass".into()));
        assert_eq!(
            argv,
            ["--no-system-proxy", "--proxy-bypass", "new-bypass"].map(std::ffi::OsString::from)
        );
    }

    #[test]
    #[cfg(not(unix))]
    fn restart_is_unsupported_on_non_unix() {
        let r = run_restart(RestartOptions::default());
        assert!(r.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn read_byte_with_timeout_succeeds_when_byte_available() {
        let mut fds = [0i32; 2];
        unsafe {
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        }
        let rd = fds[0];
        let wr = fds[1];
        let rd_fd: OwnedFd = unsafe { OwnedFd::from_raw_fd(rd) };
        let buf = *b"K";
        unsafe {
            libc::write(wr, buf.as_ptr() as *const _, 1);
            libc::close(wr);
        }
        let ok = read_byte_with_timeout(&rd_fd, std::time::Duration::from_millis(50));
        assert!(ok);
    }

    #[cfg(unix)]
    #[test]
    fn read_byte_with_timeout_returns_false_on_eof() {
        let mut fds = [0i32; 2];
        unsafe {
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        }
        let rd = fds[0];
        let wr = fds[1];
        let rd_fd: OwnedFd = unsafe { OwnedFd::from_raw_fd(rd) };
        unsafe {
            libc::close(wr);
        }
        let ok = read_byte_with_timeout(&rd_fd, std::time::Duration::from_millis(50));
        assert!(!ok);
    }

    #[cfg(unix)]
    #[test]
    fn orphan_aborts_restart_when_recorded_process_cannot_be_verified() {
        const TEST_NAME: &str =
            "commands::restart::tests::orphan_aborts_restart_when_recorded_process_cannot_be_verified";
        if std::env::var(ORPHAN_STOP_REFUSAL_CHILD_ENV).ok().as_deref() != Some("1") {
            let status = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(ORPHAN_STOP_REFUSAL_CHILD_ENV, "1")
            .env_remove("BIFROST_DATA_DIR")
            .status()
            .expect("spawn isolated orphan restart test");
            assert!(status.success(), "isolated orphan restart test failed");
            return;
        }

        let temp = tempfile::tempdir().expect("isolated Bifrost data dir");
        std::env::set_var("BIFROST_DATA_DIR", temp.path());
        bifrost_storage::ConfigManager::new(temp.path().to_path_buf()).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve test port");
        let port = listener.local_addr().expect("test listener address").port();
        drop(listener);

        let mut foreign_process = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn live foreign process");
        let runtime = crate::process::RuntimeInfo::new(
            foreign_process.id(),
            port,
            None,
            Some("127.0.0.1".to_string()),
            crate::process::RuntimeStartMode::Daemon,
        );
        write_runtime_info(&runtime).expect("write unverified runtime marker");

        let observations = std::cell::Cell::new(0);
        run_orphan_work_with_proxy_snapshot(
            ForwardedRestart {
                self_exe: std::path::PathBuf::from("/bin/false"),
                port: Some(port),
                host: None,
                log_level: None,
                force: false,
            },
            |observed_runtime| {
                observations.set(observations.get() + 1);
                assert_eq!(observed_runtime.map(|info| info.pid), Some(runtime.pid));
                None
            },
        );

        assert_eq!(observations.get(), 1);
        assert!(
            is_process_running(foreign_process.id()),
            "unverified process must remain alive"
        );
        let log = std::fs::read_to_string(orphan_log_path()).expect("read restart log");
        assert!(log.contains("run_stop failed"), "unexpected log: {log}");
        assert!(
            log.contains("aborting restart handoff: stop failed before restart handoff"),
            "unexpected log: {log}"
        );
        assert!(
            log.contains("preserved_system_proxy=false old_runtime_still_alive=true"),
            "the injected empty snapshot must leave native proxy recovery unused: {log}"
        );

        let _ = foreign_process.kill();
        let _ = foreign_process.wait();
    }

    #[cfg(unix)]
    #[test]
    fn restart_supervised_runtime_delegates_to_systemd_and_propagates_errors() {
        let manager = crate::process::RuntimeServiceManager {
            kind: crate::process::ServiceManagerKind::Systemd,
            unit: Some("bifrost.service".to_string()),
            user_scope: false,
        };
        let opts = RestartOptions {
            port: Some(19900),
            host: Some("127.0.0.1".to_string()),
            log_level: Some("debug".to_string()),
            force: false,
        };
        let called = std::cell::Cell::new(false);
        restart_supervised_runtime(&manager, &opts, |delegated| {
            called.set(true);
            assert_eq!(delegated.unit.as_deref(), Some("bifrost.service"));
            Ok(())
        })
        .expect("systemd delegation succeeds");
        assert!(called.get());

        let err = restart_supervised_runtime(&manager, &RestartOptions::default(), |_| {
            Err(bifrost_core::BifrostError::Config(
                "sudo systemctl restart bifrost.service".into(),
            ))
        })
        .expect_err("systemd delegation error propagates");
        assert!(err
            .to_string()
            .contains("sudo systemctl restart bifrost.service"));
    }

    #[cfg(unix)]
    #[test]
    fn orphan_aborts_restart_when_env_configured_listeners_cannot_be_recovered() {
        const CHILD_ENV: &str = "BIFROST_TEST_ORPHAN_ENV_FAIL_CLOSED_CHILD";
        const TEST_NAME: &str =
            "commands::restart::tests::orphan_aborts_restart_when_env_configured_listeners_cannot_be_recovered";
        if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
            let status = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env_remove("BIFROST_DATA_DIR")
            .env_remove("BIFROST_HYSTERIA2_LISTEN")
            .status()
            .expect("spawn isolated orphan env test");
            assert!(status.success());
            return;
        }

        let temp = tempfile::tempdir().expect("tempdir");
        std::env::set_var("BIFROST_DATA_DIR", temp.path());
        bifrost_storage::ConfigManager::new(temp.path().to_path_buf()).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mut sleeper = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleeper");
        let mut runtime = crate::process::RuntimeInfo::new(
            sleeper.id(),
            port,
            None,
            Some("127.0.0.1".to_string()),
            crate::process::RuntimeStartMode::Daemon,
        );
        runtime.launch.env_configured_listeners = vec!["BIFROST_HYSTERIA2_LISTEN".to_string()];
        write_runtime_info(&runtime).expect("write runtime");

        run_orphan_work_with_proxy_snapshot(
            ForwardedRestart {
                self_exe: std::path::PathBuf::from("/bin/false"),
                port: Some(port),
                host: None,
                log_level: None,
                force: false,
            },
            |_| None,
        );

        assert!(
            is_process_running(sleeper.id()),
            "live process must not be stopped when listener env cannot be recovered"
        );
        let log = std::fs::read_to_string(orphan_log_path()).expect("read restart log");
        assert!(
            log.contains("cannot recover runtime launch environment"),
            "unexpected log: {log}"
        );

        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }

    #[cfg(unix)]
    #[test]
    fn run_restart_unix_delegates_systemd_and_fails_closed_for_missing_listener_env() {
        const CHILD_ENV: &str = "BIFROST_TEST_RUN_RESTART_UNIX_GUARDS_CHILD";
        const TEST_NAME: &str =
            "commands::restart::tests::run_restart_unix_delegates_systemd_and_fails_closed_for_missing_listener_env";
        if std::env::var(CHILD_ENV).ok().as_deref() != Some("1") {
            let status = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(CHILD_ENV, "1")
            .env_remove("BIFROST_DATA_DIR")
            .env_remove("BIFROST_HYSTERIA2_LISTEN")
            .status()
            .expect("spawn isolated run_restart_unix guard test");
            assert!(status.success());
            return;
        }

        let temp = tempfile::tempdir().expect("tempdir");
        std::env::set_var("BIFROST_DATA_DIR", temp.path());
        bifrost_storage::ConfigManager::new(temp.path().to_path_buf()).unwrap();

        let mut sleeper = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn live sleeper");

        // 1. Systemd-supervised runtime with unknown unit name fails closed via systemd path.
        let mut systemd_runtime = crate::process::RuntimeInfo::new(
            sleeper.id(),
            19988,
            None,
            Some("127.0.0.1".to_string()),
            crate::process::RuntimeStartMode::Foreground,
        );
        systemd_runtime.launch.service_manager = Some(crate::process::RuntimeServiceManager {
            kind: crate::process::ServiceManagerKind::Systemd,
            unit: None,
            user_scope: false,
        });
        write_runtime_info(&systemd_runtime).expect("write systemd runtime");
        let systemd_err = run_restart_unix(RestartOptions::default())
            .expect_err("systemd runtime without unit name must fail closed");
        assert!(systemd_err.to_string().contains("managed by systemd"));
        assert!(is_process_running(sleeper.id()));

        // 2. Daemon with unrecoverable env-configured listeners fails closed before spawning orphan.
        let mut env_runtime = crate::process::RuntimeInfo::new(
            sleeper.id(),
            19988,
            None,
            Some("127.0.0.1".to_string()),
            crate::process::RuntimeStartMode::Daemon,
        );
        env_runtime.launch.env_configured_listeners = vec!["BIFROST_HYSTERIA2_LISTEN".to_string()];
        write_runtime_info(&env_runtime).expect("write env runtime");
        let env_err = run_restart_unix(RestartOptions::default())
            .expect_err("missing env snapshot must fail closed before scheduling orphan");
        assert!(env_err.to_string().contains("BIFROST_HYSTERIA2_LISTEN"));
        assert!(is_process_running(sleeper.id()));

        let _ = sleeper.kill();
        let _ = sleeper.wait();
    }
}
