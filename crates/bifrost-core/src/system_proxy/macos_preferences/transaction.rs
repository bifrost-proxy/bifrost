//! Direct only. Use an anonymous file for the bounded payload: no service
//! names, endpoints or exceptions in the process listing or shell scripts.
use super::*;
use crate::system_proxy::macos_owned::batch::{Batch, Outcome as BatchOutcome};
use std::io::{Read, Seek, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::MetadataExt;

const LIMIT: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransactionRequest {
    batch: Batch,
    owner: ProcessIdentity,
    lock: LockIdentity,
    deadline_millis: u64,
}

pub(in crate::system_proxy) fn commit_batch(batch: &Batch) -> Result<BatchOutcome> {
    let request = TransactionRequest {
        batch: batch.clone(),
        owner: originating_process()?,
        lock: current_lock_identity()?,
        deadline_millis: monotonic_millis()?.saturating_add(8000),
    };
    let bytes = serde_json::to_vec(&request)?;
    if bytes.len() as u64 > LIMIT {
        return Ok(BatchOutcome::Rejected);
    }
    let mut file = tempfile::tempfile()?;
    file.write_all(&bytes)?;
    file.rewind()?;
    let output = super::super::macos_command::run_transaction(file)?;
    // Deliberately no textual permission classification or logging.
    Ok(serde_json::from_slice(&output)?)
}

pub(super) fn dispatch_batch(mut args: impl Iterator<Item = std::ffi::OsString>) -> Result<String> {
    let invalid = || BifrostError::Config("Invalid Direct proxy transaction".into());
    let fd = args
        .next()
        .and_then(|arg| arg.to_str().and_then(|s| s.parse::<i32>().ok()))
        .filter(|fd| *fd > 2)
        .ok_or_else(invalid)?;
    // SAFETY: plain process identity queries. Never accept a set-id launch.
    if args.next().is_some() || unsafe { libc::geteuid() != 0 || libc::getuid() != 0 } {
        return Err(invalid());
    }
    // SAFETY: dup either rejects an invalid descriptor or returns a new,
    // owned descriptor. No path from a request is ever opened as root.
    let copy = unsafe { libc::dup(fd) };
    if copy < 0 {
        return Err(invalid());
    }
    let file = unsafe { std::fs::File::from_raw_fd(copy) };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 0
        || metadata.uid() != 0
        || metadata.mode() & 0o077 != 0
        || metadata.len() > LIMIT
    {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(invalid());
    }
    let request: TransactionRequest = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if unsafe { libc::getppid() } as u32 != request.owner.pid {
        return Err(invalid());
    }
    let _ownership_lock = native::inherited_lock(&request.lock)?;
    let deadline = watch_parent(&request.owner, request.deadline_millis)?;
    let mut session = native::Session::new(deadline, request.owner)?;
    Ok(serde_json::to_string(&request.batch.execute(&mut session))?)
}
