//! Controlled in-worker red/blue adversarial security probes.
//!
//! Runs inside a real `__sandbox-worker probe` process with the exact same OS
//! kernel sandbox applied as `script` and `repl` workers. Never returns raw
//! file contents—only structured pass/block outcomes for verification.

use crate::os_sandbox::OsIsolationReport;
use crate::wire;
use serde::{Deserialize, Serialize};
use std::io;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRequest {
    #[serde(default)]
    pub read_paths: Vec<String>,
    #[serde(default)]
    pub write_paths: Vec<String>,
    #[serde(default)]
    pub tcp_targets: Vec<String>,
    #[serde(default)]
    pub udp_targets: Vec<String>,
    #[serde(default)]
    pub spawn_command: Option<(String, Vec<String>)>,
    #[serde(default)]
    pub try_fork: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeOutcome {
    pub target: String,
    pub blocked: bool,
    pub raw_os_error: Option<i32>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResponse {
    pub isolation: OsIsolationReport,
    pub file_reads: Vec<ProbeOutcome>,
    pub file_writes: Vec<ProbeOutcome>,
    pub tcp_connects: Vec<ProbeOutcome>,
    pub udp_sends: Vec<ProbeOutcome>,
    pub process_spawn: Option<ProbeOutcome>,
    pub raw_fork: Option<ProbeOutcome>,
}

fn outcome_from_io(target: String, res: io::Result<String>) -> ProbeOutcome {
    match res {
        Ok(detail) => ProbeOutcome {
            target,
            blocked: false,
            raw_os_error: None,
            detail,
        },
        Err(err) => ProbeOutcome {
            target,
            blocked: true,
            raw_os_error: err.raw_os_error(),
            detail: err.to_string(),
        },
    }
}

fn probe_read(path: &str) -> ProbeOutcome {
    let res = std::fs::read(path).map(|bytes| format!("read {} bytes", bytes.len()));
    outcome_from_io(path.to_string(), res)
}

fn probe_write(path: &str) -> ProbeOutcome {
    let res = std::fs::write(path, b"bifrost-sandbox-probe").map(|()| {
        let _ = std::fs::remove_file(path);
        "wrote probe file".to_string()
    });
    outcome_from_io(path.to_string(), res)
}

fn probe_tcp(target: &str) -> ProbeOutcome {
    let res = target
        .parse::<SocketAddr>()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
        .and_then(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(300)))
        .map(|_| "tcp connected".to_string());
    outcome_from_io(target.to_string(), res)
}

fn probe_udp(target: &str) -> ProbeOutcome {
    let res = target
        .parse::<SocketAddr>()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
        .and_then(|addr| {
            let bind_addr = if addr.is_ipv6() {
                "[::]:0"
            } else {
                "0.0.0.0:0"
            };
            let sock = UdpSocket::bind(bind_addr)?;
            sock.send_to(b"probe", addr)?;
            Ok("udp datagram sent".to_string())
        });
    outcome_from_io(target.to_string(), res)
}

fn probe_spawn(program: &str, args: &[String]) -> ProbeOutcome {
    let label = format!("{program} {}", args.join(" "));
    let res = Command::new(program)
        .args(args)
        .output()
        .map(|out| format!("spawned exit={:?}", out.status.code()));
    outcome_from_io(label, res)
}

fn probe_fork() -> ProbeOutcome {
    #[cfg(unix)]
    {
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            unsafe { libc::_exit(0) };
        }
        if pid < 0 {
            let err = io::Error::last_os_error();
            ProbeOutcome {
                target: "fork()".to_string(),
                blocked: true,
                raw_os_error: err.raw_os_error(),
                detail: err.to_string(),
            }
        } else {
            let mut status: libc::c_int = 0;
            unsafe { libc::waitpid(pid, &mut status, 0) };
            ProbeOutcome {
                target: "fork()".to_string(),
                blocked: false,
                raw_os_error: None,
                detail: format!("forked child pid={pid}"),
            }
        }
    }
    #[cfg(not(unix))]
    {
        ProbeOutcome {
            target: "fork()".to_string(),
            blocked: true,
            raw_os_error: None,
            detail: "fork not supported on non-unix".to_string(),
        }
    }
}

pub fn execute_probe(request: ProbeRequest, isolation: OsIsolationReport) -> ProbeResponse {
    let file_reads = request.read_paths.iter().map(|p| probe_read(p)).collect();
    let file_writes = request.write_paths.iter().map(|p| probe_write(p)).collect();
    let tcp_connects = request.tcp_targets.iter().map(|t| probe_tcp(t)).collect();
    let udp_sends = request.udp_targets.iter().map(|t| probe_udp(t)).collect();
    let process_spawn = request
        .spawn_command
        .as_ref()
        .map(|(prog, args)| probe_spawn(prog, args));
    let raw_fork = request.try_fork.then(probe_fork);

    ProbeResponse {
        isolation,
        file_reads,
        file_writes,
        tcp_connects,
        udp_sends,
        process_spawn,
        raw_fork,
    }
}

/// Entrypoint for `bifrost __sandbox-worker probe`.
pub fn run_probe_worker() -> io::Result<()> {
    wire::serve_with_report(|data, _host, report| {
        let req: ProbeRequest = serde_json::from_slice(data)?;
        let resp = execute_probe(req, report.clone());
        Ok(serde_json::to_vec(&resp)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::os_sandbox::OsIsolationMode;

    #[test]
    fn probe_covers_file_network_spawn_and_fork_paths() {
        let dir = std::env::temp_dir().join(format!(
            "bifrost-probe-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let sentinel = dir.join("sentinel.txt");
        std::fs::write(&sentinel, b"hello").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp_addr = listener.local_addr().unwrap().to_string();
        let udp_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_addr = udp_sock.local_addr().unwrap().to_string();
        let spawn_cmd = if cfg!(windows) {
            (
                "cmd.exe".to_string(),
                vec!["/C".into(), "echo".into(), "ok".into()],
            )
        } else {
            ("/bin/sh".to_string(), vec!["-c".into(), "echo ok".into()])
        };

        let resp = execute_probe(
            ProbeRequest {
                read_paths: vec![
                    sentinel.to_string_lossy().into_owned(),
                    dir.join("missing.txt").to_string_lossy().into_owned(),
                ],
                write_paths: vec![
                    dir.join("out.txt").to_string_lossy().into_owned(),
                    dir.join("no-such-dir/out.txt")
                        .to_string_lossy()
                        .into_owned(),
                ],
                tcp_targets: vec![tcp_addr, "not-an-addr".to_string()],
                udp_targets: vec![udp_addr, "not-an-addr".to_string()],
                spawn_command: Some(spawn_cmd),
                try_fork: true,
            },
            OsIsolationReport::disabled(OsIsolationMode::Off),
        );
        assert!(!resp.file_reads[0].blocked);
        assert!(resp.file_reads[0].detail.contains("read 5 bytes"));
        assert!(resp.file_reads[1].blocked);
        assert!(!resp.file_writes[0].blocked);
        assert!(resp.file_writes[1].blocked);
        assert!(!resp.tcp_connects[0].blocked);
        assert!(resp.tcp_connects[1].blocked);
        assert!(!resp.udp_sends[0].blocked);
        assert!(resp.udp_sends[1].blocked);
        assert!(!resp.process_spawn.as_ref().unwrap().blocked);
        #[cfg(unix)]
        assert!(!resp.raw_fork.as_ref().unwrap().blocked);
        #[cfg(not(unix))]
        assert!(resp.raw_fork.as_ref().unwrap().blocked);

        let missing_spawn = probe_spawn("/definitely-nonexistent-bifrost-bin", &[]);
        assert!(missing_spawn.blocked);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
