//! Linux kernel hard sandbox:
//! 1. `PR_SET_NO_NEW_PRIVS` + `PR_SET_DUMPABLE=0`
//! 2. `setrlimit` (`RLIMIT_CORE=0`, `RLIMIT_NOFILE=64`, `RLIMIT_AS=2GiB`, `RLIMIT_MEMLOCK=0`)
//! 3. Landlock LSM (Linux 5.13+, zero FS + zero TCP net permissions, ABI v1..v5; smooth downgrade
//!    on older kernels in `auto` mode)
//! 4. seccomp-bpf syscall allowlist (`SECCOMP_FILTER_FLAG_TSYNC`, arch-validated for both
//!    `x86_64` and `aarch64`, returning `EPERM` for disallowed syscalls)

use super::{OsIsolationMode, OsIsolationReport, PreRuntimeState};
use std::io;
use std::os::raw::{c_int, c_long};

const PR_SET_DUMPABLE: c_int = 4;
const PR_SET_NO_NEW_PRIVS: c_int = 38;
const PR_SET_SECCOMP: c_int = 22;
const SECCOMP_MODE_FILTER: libc::c_ulong = 2;

const SECCOMP_SET_MODE_FILTER: libc::c_ulong = 1;
const SECCOMP_FILTER_FLAG_TSYNC: libc::c_ulong = 1;

// Landlock raw syscall numbers (identical on x86_64 and aarch64).
const SYS_LANDLOCK_CREATE_RULESET: c_long = 444;
const SYS_LANDLOCK_RESTRICT_SELF: c_long = 446;
const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;

// Landlock FS access rights by ABI version.
const LANDLOCK_ACCESS_FS_V1: u64 = (1 << 0)
    | (1 << 1)
    | (1 << 2)
    | (1 << 3)
    | (1 << 4)
    | (1 << 5)
    | (1 << 6)
    | (1 << 7)
    | (1 << 8)
    | (1 << 9)
    | (1 << 10)
    | (1 << 11)
    | (1 << 12);
const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13; // ABI v2
const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14; // ABI v3
const LANDLOCK_ACCESS_FS_IOCTL_DEV: u64 = 1 << 15; // ABI v5

// Landlock Net access rights (ABI v4+).
const LANDLOCK_ACCESS_NET_BIND_TCP: u64 = 1 << 0;
const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;

// BPF constants for seccomp.
const BPF_LD: u16 = 0x00;
const BPF_W: u16 = 0x00;
const BPF_ABS: u16 = 0x20;
const BPF_JMP: u16 = 0x05;
const BPF_JEQ: u16 = 0x10;
const BPF_K: u16 = 0x00;
const BPF_RET: u16 = 0x06;

const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;

const OFFSET_NR: u32 = 0; // offsetof(struct seccomp_data, nr)
const OFFSET_ARCH: u32 = 4; // offsetof(struct seccomp_data, arch)

#[cfg(any(target_arch = "x86_64", test))]
const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;
#[cfg(any(target_arch = "aarch64", test))]
const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;

const ADDRESS_SPACE_LIMIT_BYTES: libc::rlim_t = 2 * 1024 * 1024 * 1024;
const NOFILE_LIMIT: libc::rlim_t = 64;

#[repr(C)]
struct LandlockRulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

fn lower_rlimit(resource: libc::__rlimit_resource_t, desired: libc::rlim_t) -> io::Result<()> {
    let mut current = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::getrlimit(resource, &mut current) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let next_max = current.rlim_max.min(desired);
    let next = libc::rlimit {
        rlim_cur: next_max,
        rlim_max: next_max,
    };
    if unsafe { libc::setrlimit(resource, &next) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn apply_rlimits() -> io::Result<()> {
    lower_rlimit(libc::RLIMIT_CORE, 0)?;
    lower_rlimit(libc::RLIMIT_NOFILE, NOFILE_LIMIT)?;
    lower_rlimit(libc::RLIMIT_AS, ADDRESS_SPACE_LIMIT_BYTES)?;
    let _ = lower_rlimit(libc::RLIMIT_MEMLOCK, 0);
    Ok(())
}

fn apply_no_new_privs() -> io::Result<()> {
    if unsafe { libc::prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // Best-effort disable ptrace/core dump attachment.
    let _ = unsafe { libc::prctl(PR_SET_DUMPABLE, 0, 0, 0, 0) };
    Ok(())
}

fn landlock_masks_for_abi(abi: c_long) -> (u64, u64, usize) {
    let mut fs_mask = LANDLOCK_ACCESS_FS_V1;
    if abi >= 2 {
        fs_mask |= LANDLOCK_ACCESS_FS_REFER;
    }
    if abi >= 3 {
        fs_mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
    }
    if abi >= 5 {
        fs_mask |= LANDLOCK_ACCESS_FS_IOCTL_DEV;
    }
    let net_mask = if abi >= 4 {
        LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP
    } else {
        0
    };
    let attr_size = if abi >= 4 {
        std::mem::size_of::<LandlockRulesetAttr>()
    } else {
        std::mem::size_of::<u64>()
    };
    (fs_mask, net_mask, attr_size)
}

fn apply_landlock_zero_access() -> Result<String, String> {
    let abi = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            std::ptr::null::<LandlockRulesetAttr>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    if abi < 0 {
        let err = io::Error::last_os_error();
        return Err(format!("landlock unavailable: {err}"));
    }
    let (fs_mask, net_mask, attr_size) = landlock_masks_for_abi(abi);
    let attr = LandlockRulesetAttr {
        handled_access_fs: fs_mask,
        handled_access_net: net_mask,
    };
    let ruleset_fd = unsafe {
        libc::syscall(
            SYS_LANDLOCK_CREATE_RULESET,
            &attr as *const LandlockRulesetAttr,
            attr_size,
            0u32,
        )
    };
    if ruleset_fd < 0 {
        let err = io::Error::last_os_error();
        return Err(format!("landlock_create_ruleset failed: {err}"));
    }
    // Zero rules added: deny all handled filesystem and TCP network accesses.
    let rc = unsafe { libc::syscall(SYS_LANDLOCK_RESTRICT_SELF, ruleset_fd as c_int, 0u32) };
    let restrict_err = if rc != 0 {
        Some(io::Error::last_os_error())
    } else {
        None
    };
    unsafe { libc::close(ruleset_fd as c_int) };
    if let Some(err) = restrict_err {
        return Err(format!("landlock_restrict_self failed: {err}"));
    }
    Ok(format!("landlock_v{abi}"))
}

/// Allowed syscalls on x86_64 for an already-initialized QuickJS + Tokio worker.
/// Deliberately omits all path/FS open/create/stat/unlink, socket/connect/bind,
/// fork/vfork/clone/clone3/execve/execveat, ptrace, mount, and namespace syscalls.
#[cfg(any(target_arch = "x86_64", test))]
pub(crate) const ALLOWED_SYSCALLS_X86_64: &[u32] = &[
    0,   // read
    1,   // write
    3,   // close
    5,   // fstat
    7,   // poll
    8,   // lseek
    9,   // mmap
    10,  // mprotect
    11,  // munmap
    12,  // brk
    13,  // rt_sigaction
    14,  // rt_sigprocmask
    15,  // rt_sigreturn
    16,  // ioctl
    17,  // pread64
    18,  // pwrite64
    19,  // readv
    20,  // writev
    24,  // sched_yield
    25,  // mremap
    28,  // madvise
    35,  // nanosleep
    39,  // getpid
    60,  // exit
    72,  // fcntl
    96,  // gettimeofday
    102, // getuid
    104, // getgid
    107, // geteuid
    108, // getegid
    131, // sigaltstack
    186, // gettid
    202, // futex
    204, // sched_getaffinity
    219, // restart_syscall
    228, // clock_gettime
    229, // clock_getres
    230, // clock_nanosleep
    231, // exit_group
    232, // epoll_wait
    233, // epoll_ctl
    234, // tgkill
    270, // pselect6
    271, // ppoll
    273, // set_robust_list
    274, // get_robust_list
    281, // epoll_pwait
    290, // eventfd2
    291, // epoll_create1
    318, // getrandom
    324, // membarrier
    334, // rseq
    441, // epoll_pwait2
    449, // futex_waitv
];

/// Allowed syscalls on aarch64 for an already-initialized QuickJS + Tokio worker.
/// Deliberately omits openat/openat2/newfstatat/statx/unlinkat/mkdirat,
/// socket/connect/bind/sendto/recvfrom, clone/clone3/execve/execveat, ptrace,
/// mount, and namespace syscalls.
#[cfg(any(target_arch = "aarch64", test))]
pub(crate) const ALLOWED_SYSCALLS_AARCH64: &[u32] = &[
    19,  // eventfd2
    20,  // epoll_create1
    21,  // epoll_ctl
    22,  // epoll_pwait
    25,  // fcntl
    29,  // ioctl
    57,  // close
    62,  // lseek
    63,  // read
    64,  // write
    65,  // readv
    66,  // writev
    67,  // pread64
    68,  // pwrite64
    72,  // pselect6
    73,  // ppoll
    80,  // fstat
    93,  // exit
    94,  // exit_group
    98,  // futex
    99,  // set_robust_list
    100, // get_robust_list
    101, // nanosleep
    113, // clock_gettime
    114, // clock_getres
    115, // clock_nanosleep
    123, // sched_getaffinity
    124, // sched_yield
    128, // restart_syscall
    131, // tgkill
    132, // sigaltstack
    134, // rt_sigaction
    135, // rt_sigprocmask
    139, // rt_sigreturn
    169, // gettimeofday
    172, // getpid
    174, // getuid
    175, // geteuid
    176, // getgid
    177, // getegid
    178, // gettid
    214, // brk
    215, // munmap
    216, // mremap
    222, // mmap
    226, // mprotect
    233, // madvise
    278, // getrandom
    283, // membarrier
    293, // rseq
    441, // epoll_pwait2
    449, // futex_waitv
];

fn build_seccomp_bpf(expected_arch: u32, allowed_syscalls: &[u32]) -> Vec<SockFilter> {
    let mut filter = Vec::with_capacity(allowed_syscalls.len() + 6);
    // Load arch and kill process on mismatch (prevents 32-bit/compat syscall confusion).
    filter.push(SockFilter {
        code: BPF_LD | BPF_W | BPF_ABS,
        jt: 0,
        jf: 0,
        k: OFFSET_ARCH,
    });
    filter.push(SockFilter {
        code: BPF_JMP | BPF_JEQ | BPF_K,
        jt: 1,
        jf: 0,
        k: expected_arch,
    });
    filter.push(SockFilter {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_KILL_PROCESS,
    });
    // Load syscall number.
    filter.push(SockFilter {
        code: BPF_LD | BPF_W | BPF_ABS,
        jt: 0,
        jf: 0,
        k: OFFSET_NR,
    });
    // Compare against each allowed syscall; jump to ALLOW at end on match.
    let total = allowed_syscalls.len();
    for (idx, &nr) in allowed_syscalls.iter().enumerate() {
        let remaining_checks = total - 1 - idx;
        // Instructions between here and ALLOW: `remaining_checks` checks + 1 default ERRNO return.
        let jump_to_allow = (remaining_checks + 1) as u8;
        filter.push(SockFilter {
            code: BPF_JMP | BPF_JEQ | BPF_K,
            jt: jump_to_allow,
            jf: 0,
            k: nr,
        });
    }
    // Default action: return EPERM.
    filter.push(SockFilter {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ERRNO | (libc::EPERM as u32 & 0xFFFF),
    });
    // Allow target.
    filter.push(SockFilter {
        code: BPF_RET | BPF_K,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ALLOW,
    });
    filter
}

fn current_arch_filter() -> io::Result<Vec<SockFilter>> {
    #[cfg(target_arch = "x86_64")]
    {
        Ok(build_seccomp_bpf(
            AUDIT_ARCH_X86_64,
            ALLOWED_SYSCALLS_X86_64,
        ))
    }
    #[cfg(target_arch = "aarch64")]
    {
        Ok(build_seccomp_bpf(
            AUDIT_ARCH_AARCH64,
            ALLOWED_SYSCALLS_AARCH64,
        ))
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "seccomp-bpf allowlist is only implemented for x86_64 and aarch64",
        ))
    }
}

fn apply_seccomp_bpf() -> io::Result<()> {
    let filter = current_arch_filter()?;
    let prog = SockFprog {
        len: filter.len() as u16,
        filter: filter.as_ptr(),
    };
    // Prefer seccomp(SECCOMP_SET_MODE_FILTER, TSYNC) so all worker threads
    // (including Tokio worker and sandbox-input reader) are locked atomically.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_TSYNC,
            &prog as *const SockFprog,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let tsync_err = io::Error::last_os_error();
    if tsync_err.raw_os_error() == Some(libc::ENOSYS) {
        if unsafe { libc::prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog) } == 0 {
            return Ok(());
        }
        return Err(io::Error::last_os_error());
    }
    Err(tsync_err)
}

pub(super) fn apply_pre_runtime(mode: OsIsolationMode) -> io::Result<PreRuntimeState> {
    let mut state = PreRuntimeState::default();
    match apply_no_new_privs() {
        Ok(()) => state.no_new_privs_applied = true,
        Err(err) => {
            if mode == OsIsolationMode::Strict {
                return Err(io::Error::other(format!(
                    "Linux PR_SET_NO_NEW_PRIVS failed: {err}"
                )));
            }
        }
    }
    match apply_rlimits() {
        Ok(()) => state.rlimit_applied = true,
        Err(err) => {
            if mode == OsIsolationMode::Strict {
                return Err(io::Error::other(format!("Linux setrlimit failed: {err}")));
            }
        }
    }
    // Apply Landlock before spawning worker threads so every child thread
    // inherits the zero-access Landlock domain.
    if state.no_new_privs_applied {
        let ll = apply_landlock_zero_access();
        if mode == OsIsolationMode::Strict {
            if let Err(ref msg) = ll {
                return Err(io::Error::other(format!("Linux Landlock failed: {msg}")));
            }
        }
        state.landlock_status = Some(ll);
    }
    Ok(state)
}

fn assemble_linux_report(
    mode: OsIsolationMode,
    no_new_privs_applied: bool,
    rlimit_applied: bool,
    landlock_status: Option<Result<String, String>>,
    seccomp_result: io::Result<()>,
) -> io::Result<OsIsolationReport> {
    let mut mechanisms = Vec::new();
    let mut degradation_reasons = Vec::new();

    if no_new_privs_applied {
        mechanisms.push("no_new_privs".to_string());
    } else {
        degradation_reasons.push("PR_SET_NO_NEW_PRIVS failed".to_string());
    }

    if rlimit_applied {
        mechanisms.push("rlimit".to_string());
    } else {
        degradation_reasons.push("setrlimit failed".to_string());
    }

    match landlock_status {
        Some(Ok(tag)) => mechanisms.push(tag),
        Some(Err(reason)) => degradation_reasons.push(reason),
        None => degradation_reasons.push("landlock skipped (no_new_privs unavailable)".to_string()),
    }

    match seccomp_result {
        Ok(()) => mechanisms.push("seccomp_bpf".to_string()),
        Err(err) => {
            if mode == OsIsolationMode::Strict {
                return Err(io::Error::other(format!("Linux seccomp-bpf failed: {err}")));
            }
            degradation_reasons.push(format!("seccomp-bpf failed: {err}"));
        }
    }

    let active = mechanisms
        .iter()
        .any(|m| m == "seccomp_bpf" || m.starts_with("landlock_"));
    let degraded = !degradation_reasons.is_empty();
    if mechanisms.is_empty() {
        mechanisms.push("none".to_string());
    }

    Ok(OsIsolationReport {
        platform: "linux".to_string(),
        requested_mode: mode,
        active,
        degraded,
        mechanisms,
        degradation_reason: (!degradation_reasons.is_empty())
            .then(|| degradation_reasons.join("; ")),
    })
}

pub(super) fn apply_worker_sandbox(
    mode: OsIsolationMode,
    pre: Option<PreRuntimeState>,
) -> io::Result<OsIsolationReport> {
    let state = match pre {
        Some(existing) if existing.no_new_privs_applied => existing,
        _ => apply_pre_runtime(mode)?,
    };
    assemble_linux_report(
        mode,
        state.no_new_privs_applied,
        state.rlimit_applied,
        state.landlock_status,
        apply_seccomp_bpf(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landlock_masks_scale_by_abi_version() {
        let (fs1, net1, sz1) = landlock_masks_for_abi(1);
        assert_eq!(fs1, LANDLOCK_ACCESS_FS_V1);
        assert_eq!(net1, 0);
        assert_eq!(sz1, 8);

        let (fs2, _, _) = landlock_masks_for_abi(2);
        assert_eq!(fs2, LANDLOCK_ACCESS_FS_V1 | LANDLOCK_ACCESS_FS_REFER);

        let (fs3, _, sz3) = landlock_masks_for_abi(3);
        assert_eq!(
            fs3,
            LANDLOCK_ACCESS_FS_V1 | LANDLOCK_ACCESS_FS_REFER | LANDLOCK_ACCESS_FS_TRUNCATE
        );
        assert_eq!(sz3, 8);

        let (_, net4, sz4) = landlock_masks_for_abi(4);
        assert_eq!(
            net4,
            LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP
        );
        assert_eq!(sz4, 16);

        let (fs5, net5, sz5) = landlock_masks_for_abi(5);
        assert_ne!(fs5 & LANDLOCK_ACCESS_FS_IOCTL_DEV, 0);
        assert_eq!(net5, net4);
        assert_eq!(sz5, 16);
    }

    #[test]
    fn assemble_linux_report_handles_full_degraded_and_strict_failure() {
        let full = assemble_linux_report(
            OsIsolationMode::Strict,
            true,
            true,
            Some(Ok("landlock_v4".into())),
            Ok(()),
        )
        .unwrap();
        assert!(full.active);
        assert!(!full.degraded);
        assert_eq!(
            full.mechanisms,
            vec!["no_new_privs", "rlimit", "landlock_v4", "seccomp_bpf"]
        );

        let degraded = assemble_linux_report(
            OsIsolationMode::Auto,
            true,
            true,
            Some(Err("landlock unavailable".into())),
            Ok(()),
        )
        .unwrap();
        assert!(degraded.active);
        assert!(degraded.degraded);
        assert_eq!(
            degraded.mechanisms,
            vec!["no_new_privs", "rlimit", "seccomp_bpf"]
        );
        assert!(degraded
            .degradation_reason
            .as_deref()
            .unwrap()
            .contains("landlock unavailable"));

        let none = assemble_linux_report(
            OsIsolationMode::Auto,
            false,
            false,
            None,
            Err(io::Error::other("seccomp failed")),
        )
        .unwrap();
        assert!(!none.active);
        assert!(none.degraded);
        assert_eq!(none.mechanisms, vec!["none"]);

        assert!(assemble_linux_report(
            OsIsolationMode::Strict,
            true,
            true,
            Some(Ok("landlock_v4".into())),
            Err(io::Error::other("seccomp failed")),
        )
        .is_err());
    }

    #[test]
    fn lower_rlimit_preserves_valid_limit_and_rejects_invalid_resource() {
        assert!(lower_rlimit(libc::RLIMIT_CORE, libc::RLIM_INFINITY).is_ok());
        assert!(lower_rlimit(9999 as libc::__rlimit_resource_t, 0).is_err());
    }

    #[test]
    fn seccomp_allowlists_exclude_dangerous_syscalls_on_both_arches() {
        // x86_64 dangerous syscalls: open(2), openat(257), socket(41), connect(42),
        // fork(57), vfork(58), clone(56), clone3(435), execve(59), execveat(322), ptrace(101)
        for forbidden in [2u32, 257, 41, 42, 57, 58, 56, 435, 59, 322, 101] {
            assert!(
                !ALLOWED_SYSCALLS_X86_64.contains(&forbidden),
                "x86_64 forbidden syscall {forbidden} must not be allowed"
            );
        }
        // aarch64 dangerous syscalls: openat(56), socket(198), connect(203),
        // clone(220), clone3(435), execve(221), execveat(281), ptrace(117)
        for forbidden in [56u32, 198, 203, 220, 435, 221, 281, 117] {
            assert!(
                !ALLOWED_SYSCALLS_AARCH64.contains(&forbidden),
                "aarch64 forbidden syscall {forbidden} must not be allowed"
            );
        }
    }

    #[test]
    fn seccomp_bpf_jump_offsets_fit_and_terminate_with_allow() {
        for (arch, syscalls) in [
            (AUDIT_ARCH_X86_64, ALLOWED_SYSCALLS_X86_64),
            (AUDIT_ARCH_AARCH64, ALLOWED_SYSCALLS_AARCH64),
        ] {
            assert!(syscalls.len() < 250);
            let prog = build_seccomp_bpf(arch, syscalls);
            assert_eq!(prog.len(), syscalls.len() + 6);
            assert_eq!(prog[2].k, SECCOMP_RET_KILL_PROCESS);
            assert_eq!(prog[prog.len() - 1].k, SECCOMP_RET_ALLOW);
            assert_eq!(
                prog[prog.len() - 2].k,
                SECCOMP_RET_ERRNO | (libc::EPERM as u32 & 0xFFFF)
            );
            // Every compare instruction must jump directly to the final ALLOW instruction.
            let allow_idx = prog.len() - 1;
            for (i, ins) in prog[4..prog.len() - 2].iter().enumerate() {
                let pc = 4 + i;
                assert_eq!(pc + 1 + ins.jt as usize, allow_idx);
            }
        }
    }
}
