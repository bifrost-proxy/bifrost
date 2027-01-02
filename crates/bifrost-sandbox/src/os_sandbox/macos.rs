//! macOS Seatbelt (`sandbox_init` / SBPL) + `setrlimit` hard sandbox.
//!
//! Applied in-place inside the worker after runtime initialization and stdin
//! reader startup, before the readiness handshake or any JavaScript execution.

use super::{OsIsolationMode, OsIsolationReport};
use std::ffi::{CStr, CString};
use std::io;
use std::os::raw::{c_char, c_int};

const SBPL_PROFILE: &str = "\
(version 1)
(deny default)
(allow process-info-pidinfo (target self))
(allow signal (target self))
(allow sysctl-read)
";

extern "C" {
    fn sandbox_init(profile: *const c_char, flags: u64, errorbuf: *mut *mut c_char) -> c_int;
    fn sandbox_free_error(errorbuf: *mut c_char);
}

fn lower_rlimit(resource: c_int, desired: libc::rlim_t) -> io::Result<()> {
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
    lower_rlimit(libc::RLIMIT_NOFILE, 64)?;
    Ok(())
}

fn apply_seatbelt() -> io::Result<()> {
    let profile =
        CString::new(SBPL_PROFILE).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut err_buf: *mut c_char = std::ptr::null_mut();
    let rc = unsafe { sandbox_init(profile.as_ptr(), 0, &mut err_buf) };
    if rc != 0 {
        let message = if !err_buf.is_null() {
            let msg = unsafe { CStr::from_ptr(err_buf) }
                .to_string_lossy()
                .into_owned();
            unsafe { sandbox_free_error(err_buf) };
            msg
        } else {
            io::Error::last_os_error().to_string()
        };
        return Err(io::Error::other(format!(
            "macOS sandbox_init failed: {message}"
        )));
    }
    if !err_buf.is_null() {
        unsafe { sandbox_free_error(err_buf) };
    }
    Ok(())
}

fn assemble_macos_report(
    mode: OsIsolationMode,
    rlimit_res: io::Result<()>,
    seatbelt_res: io::Result<()>,
) -> io::Result<OsIsolationReport> {
    let mut mechanisms = Vec::new();
    let mut degradation_reasons = Vec::new();

    match rlimit_res {
        Ok(()) => mechanisms.push("rlimit".to_string()),
        Err(err) => {
            if mode == OsIsolationMode::Strict {
                return Err(io::Error::other(format!("macOS setrlimit failed: {err}")));
            }
            degradation_reasons.push(format!("rlimit failed: {err}"));
        }
    }

    match seatbelt_res {
        Ok(()) => mechanisms.push("seatbelt".to_string()),
        Err(err) => {
            if mode == OsIsolationMode::Strict {
                return Err(err);
            }
            degradation_reasons.push(err.to_string());
        }
    }

    let active = mechanisms.iter().any(|m| m == "seatbelt");
    let degraded = !degradation_reasons.is_empty();
    if mechanisms.is_empty() {
        mechanisms.push("none".to_string());
    }

    Ok(OsIsolationReport {
        platform: "macos".to_string(),
        requested_mode: mode,
        active,
        degraded,
        mechanisms,
        degradation_reason: (!degradation_reasons.is_empty())
            .then(|| degradation_reasons.join("; ")),
    })
}

pub(super) fn apply_worker_sandbox(mode: OsIsolationMode) -> io::Result<OsIsolationReport> {
    assemble_macos_report(mode, apply_rlimits(), apply_seatbelt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sbpl_profile_is_default_deny_without_file_net_or_process_allows() {
        assert!(SBPL_PROFILE.contains("(version 1)"));
        assert!(SBPL_PROFILE.contains("(deny default)"));
        assert!(!SBPL_PROFILE.contains("file-read"));
        assert!(!SBPL_PROFILE.contains("file-write"));
        assert!(!SBPL_PROFILE.contains("network"));
        assert!(!SBPL_PROFILE.contains("process-fork"));
        assert!(!SBPL_PROFILE.contains("process-exec"));
    }

    #[test]
    fn assemble_macos_report_handles_full_degraded_and_strict_failure() {
        let full = assemble_macos_report(OsIsolationMode::Strict, Ok(()), Ok(())).unwrap();
        assert!(full.active);
        assert!(!full.degraded);
        assert_eq!(full.mechanisms, vec!["rlimit", "seatbelt"]);
        assert!(full.degradation_reason.is_none());

        let partial = assemble_macos_report(
            OsIsolationMode::Auto,
            Err(io::Error::other("rlimit err")),
            Ok(()),
        )
        .unwrap();
        assert!(partial.active);
        assert!(partial.degraded);
        assert_eq!(partial.mechanisms, vec!["seatbelt"]);
        assert!(partial
            .degradation_reason
            .as_deref()
            .unwrap()
            .contains("rlimit err"));

        let none = assemble_macos_report(
            OsIsolationMode::Auto,
            Err(io::Error::other("rlimit err")),
            Err(io::Error::other("seatbelt err")),
        )
        .unwrap();
        assert!(!none.active);
        assert!(none.degraded);
        assert_eq!(none.mechanisms, vec!["none"]);

        assert!(assemble_macos_report(
            OsIsolationMode::Strict,
            Err(io::Error::other("rlimit err")),
            Ok(()),
        )
        .is_err());
        assert!(assemble_macos_report(
            OsIsolationMode::Strict,
            Ok(()),
            Err(io::Error::other("seatbelt err")),
        )
        .is_err());
    }

    #[test]
    fn lower_rlimit_preserves_valid_limit_and_rejects_invalid_resource() {
        assert!(lower_rlimit(libc::RLIMIT_CORE, libc::RLIM_INFINITY).is_ok());
        assert!(lower_rlimit(-1, 0).is_err());
    }
}
