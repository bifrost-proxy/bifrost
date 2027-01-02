//! Private, length-delimited stdio protocol. Zero identifies a job or its
//! result. Non-zero IDs multiplex concurrent host calls during that job.
use crate::os_sandbox::{self, OsIsolationMode, OsIsolationReport, PreRuntimeState};
use parking_lot::Mutex;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::{mpsc, Arc};
use tokio::sync::oneshot;

pub const PROTOCOL_V2: &str = "bifrost-sandbox-v2";
const MAX_FRAME: usize = 64 * 1024 * 1024;
const MAX_PENDING: usize = 64;

/// Readiness handshake sent by every sandbox worker after OS isolation is
/// applied and before any job is read or executed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handshake {
    pub protocol: String,
    pub isolation: OsIsolationReport,
}

impl Handshake {
    pub fn new(isolation: OsIsolationReport) -> Self {
        Self {
            protocol: PROTOCOL_V2.to_string(),
            isolation,
        }
    }
}

// Bound the parent allocation during JSON encoding, including escaped strings.
pub(crate) fn serialize(value: &impl Serialize) -> io::Result<Vec<u8>> {
    struct Frame(Vec<u8>);
    impl Write for Frame {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_FRAME - self.0.len() {
                return Err(io::Error::other("sandbox frame exceeds 64 MiB"));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut frame = Frame(Vec::new());
    serde_json::to_writer(&mut frame, value)?;
    Ok(frame.0)
}

pub(crate) fn write(mut w: impl Write, id: u64, data: &[u8]) -> io::Result<()> {
    if data.len() > MAX_FRAME {
        return Err(io::Error::other("sandbox frame exceeds 64 MiB"));
    }
    w.write_all(&(data.len() as u32).to_le_bytes())?;
    w.write_all(&id.to_le_bytes())?;
    w.write_all(data)?;
    w.flush()
}

pub(crate) fn read(mut r: impl Read) -> io::Result<(u64, Vec<u8>)> {
    let mut len = [0; 4];
    let mut id = [0; 8];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid sandbox frame",
        ));
    }
    r.read_exact(&mut id)?;
    let mut data = vec![0; len];
    r.read_exact(&mut data)?;
    Ok((u64::from_le_bytes(id), data))
}

#[derive(Default)]
struct Calls {
    next: u64,
    replies: HashMap<u64, oneshot::Sender<Vec<u8>>>,
}

/// Worker-side handle to the current job's capabilities. No listening socket.
#[derive(Clone, Default)]
pub struct Host(Arc<Mutex<Calls>>);

impl Host {
    pub async fn call<T: Serialize, U: DeserializeOwned>(&self, request: T) -> io::Result<U> {
        let data = serialize(&request)?;
        let (tx, rx) = oneshot::channel();
        {
            let mut calls = self.0.lock();
            if calls.replies.len() >= MAX_PENDING {
                return Err(io::Error::other("too many pending sandbox callbacks"));
            }
            calls.next += 1;
            let id = calls.next;
            calls.replies.insert(id, tx);
            write(io::stdout().lock(), id, &data)?;
        }
        let data = rx
            .await
            .map_err(|_| io::Error::other("sandbox job ended"))?;
        Ok(serde_json::from_slice(&data)?)
    }

    pub fn blocking<T: Serialize, U: DeserializeOwned>(&self, request: T) -> io::Result<U> {
        futures::executor::block_on(self.call(request))
    }
}

/// Serve worker jobs after locking down the OS sandbox.
pub fn serve(mut run: impl FnMut(&[u8], &Host) -> io::Result<Vec<u8>>) -> io::Result<()> {
    serve_with_pre_state(None, move |data, host, _report| run(data, host))
}

/// Serve worker jobs with access to the active [`OsIsolationReport`].
pub fn serve_with_report(
    run: impl FnMut(&[u8], &Host, &OsIsolationReport) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    serve_with_pre_state(None, run)
}

// Keep reading even when JS or a native function is blocked. An inherited
// pipe closing on parent death must never leave a detached worker running.
pub fn serve_with_pre_state(
    pre: Option<PreRuntimeState>,
    mut run: impl FnMut(&[u8], &Host, &OsIsolationReport) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    let mode = OsIsolationMode::from_env()?;
    let pre = match pre {
        Some(existing) => Some(existing),
        None => Some(os_sandbox::apply_pre_runtime(mode)?),
    };

    let host = Host::default();
    let reader = host.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("sandbox-input".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            while let Ok((id, data)) = read(&mut input) {
                if id == 0 {
                    if tx.send(data).is_err() {
                        return;
                    }
                } else if let Some(reply) = reader.0.lock().replies.remove(&id) {
                    let _ = reply.send(data);
                }
            }
            std::process::exit(0);
        })?;

    let isolation = os_sandbox::apply_worker_sandbox(mode, pre)?;
    let handshake = serialize(&Handshake::new(isolation.clone()))?;
    write(io::stdout().lock(), 0, &handshake)?;

    for data in rx {
        let response = run(&data, &host, &isolation)?;
        let mut calls = host.0.lock();
        calls.replies.clear();
        write(io::stdout().lock(), 0, &response)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_preserve_binary_and_reject_truncation_and_oversize() {
        let mut bytes = Vec::new();
        write(&mut bytes, 42, b"\0\nabc").unwrap();
        assert_eq!(read(&bytes[..]).unwrap(), (42, b"\0\nabc".to_vec()));
        assert!(read(&bytes[..14]).is_err());
        assert_eq!(
            read(&u32::MAX.to_le_bytes()[..]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn handshake_round_trips_isolation_report() {
        let report = OsIsolationReport {
            platform: "linux".into(),
            requested_mode: OsIsolationMode::Strict,
            active: true,
            degraded: false,
            mechanisms: vec![
                "no_new_privs".into(),
                "rlimit".into(),
                "landlock_v4".into(),
                "seccomp_bpf".into(),
            ],
            degradation_reason: None,
        };
        let hello = Handshake::new(report.clone());
        let encoded = serialize(&hello).unwrap();
        let decoded: Handshake = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded.protocol, PROTOCOL_V2);
        assert_eq!(decoded.isolation, report);
    }
}
