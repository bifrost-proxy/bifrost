//! Only explicitly supervised services follow an owner. An ordinary CLI daemon
//! must survive the shell that launched it.
use super::{inspect_process_identity, ProcessIdentityStatus};
use std::time::Duration;

pub(crate) const DESKTOP_OWNER: &str = "BIFROST_DESKTOP_OWNER_PID";
const TEST_OWNER: &str = "BIFROST_E2E_OWNER_PID";

#[derive(Debug, Clone, Copy)]
pub(crate) struct Owner {
    pid: u32,
    started: Option<u64>,
}

impl Owner {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let pid = value.parse::<u32>().ok()?;
        if pid <= 1 || pid == std::process::id() || pid > i32::MAX as u32 {
            return None;
        }
        Some(Self {
            pid,
            started: bifrost_core::get_process_start_time_ms(pid),
        })
    }

    pub(crate) fn from_env(key: &str) -> Option<Self> {
        Self::parse(&std::env::var(key).ok()?)
    }

    pub(crate) fn gone(self) -> bool {
        matches!(
            inspect_process_identity(self.pid, self.started),
            ProcessIdentityStatus::Exited | ProcessIdentityStatus::Reused
        )
    }
}

pub(crate) fn label(role: &str, owner: Option<u32>) {
    tracing::info!(
        role,
        pid = std::process::id(),
        owner_pid = owner,
        "Bifrost process started"
    );
    #[cfg(all(target_os = "macos", not(test)))]
    {
        // Darwin's setprogname also publishes the role through proc_name.
        // libc can retain this pointer for the lifetime of the process.
        static NAME: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
        let name = NAME.get_or_init(|| std::ffi::CString::new(role).expect("valid process role"));
        // SAFETY: the string is NUL-terminated and never freed.
        unsafe { libc::setprogname(name.as_ptr()) };
    }
}

pub(crate) fn service(desktop: bool, daemon: bool) -> Option<Owner> {
    let owner = Owner::from_env(if desktop { DESKTOP_OWNER } else { TEST_OWNER });
    let role = if desktop {
        "Bifrost Core"
    } else if daemon {
        "Bifrost Daemon"
    } else {
        "Bifrost Proxy"
    };
    label(role, owner.map(|o| o.pid));
    owner
}

pub(crate) async fn wait(owner: Option<Owner>) {
    let Some(owner) = owner else {
        return std::future::pending().await;
    };
    while !owner.gone() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    tracing::info!(
        owner_pid = owner.pid,
        "service owner exited; starting normal shutdown"
    );
}

// Stdin EOF is the normal stop protocol. A worker stuck in a request, or an
// inherited writer keeping stdin open, can prevent EOF. A broken reply pipe
// means that no client can use the result, even if a wrapper is still alive.
#[cfg(unix)]
fn disconnected(fd: libc::c_int) -> bool {
    let mut poll = libc::pollfd {
        fd,
        // Darwin reports HUP on a pipe writer only for a registered event.
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: one valid pollfd and a zero timeout. Never consume protocol data.
    (unsafe { libc::poll(&mut poll, 1, 0) > 0 })
        && (poll.revents & (libc::POLLERR | libc::POLLHUP)) != 0
}

#[cfg(unix)]
fn stdout_is_pipe() -> bool {
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: fstat initializes the buffer on success.
    unsafe {
        libc::fstat(libc::STDOUT_FILENO, stat.as_mut_ptr()) == 0
            && stat.assume_init().st_mode & libc::S_IFMT == libc::S_IFIFO
    }
}

pub(crate) fn stdio(role: &str) {
    #[cfg(unix)]
    let parent = Some(nix::unistd::getppid().as_raw() as u32);
    #[cfg(not(unix))]
    let parent = None;
    label(role, parent);
    #[cfg(unix)]
    if stdout_is_pipe() {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(2));
            if disconnected(libc::STDOUT_FILENO) {
                std::thread::sleep(Duration::from_secs(3));
                if disconnected(libc::STDOUT_FILENO) {
                    std::process::exit(0);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn owner_identity() {
        for bad in [
            "0",
            "1",
            "-1",
            "invalid",
            "4294967295",
            &std::process::id().to_string(),
        ] {
            assert!(Owner::parse(bad).is_none());
        }
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let owner = Owner::parse(&child.id().to_string()).unwrap();
        let _ = child.wait_with_output().unwrap();
        assert!(owner.gone());
        tokio::time::timeout(Duration::from_secs(2), wait(Some(owner)))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn only_confirmed_exit_finishes_wait() {
        let alive = Owner {
            pid: std::process::id(),
            started: None,
        };
        for owner in [None, Some(alive)] {
            assert!(tokio::time::timeout(Duration::from_millis(10), wait(owner))
                .await
                .is_err());
        }
        for (desktop, daemon) in [(true, false), (false, true), (false, false)] {
            let _ = service(desktop, daemon);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_quiet_pipe_is_not_a_disconnected_client() {
        use std::os::fd::AsRawFd;
        let (read, write) = nix::unistd::pipe().unwrap();
        assert!(!disconnected(write.as_raw_fd()));
        drop(read);
        assert!(disconnected(write.as_raw_fd()));
        assert!(!disconnected(-1));
    }
}
