//! Return reports on the paired remote exec stream. The per-run listener only
//! accepts loopback connections and does not grant access to either admin API.
use bifrost_core::{BifrostError, Result};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Duration;

const TASK: &str = "BIFROST_MANAGER_TASK_ID";
const PROVIDER: &str = "BIFROST_MANAGER_PROVIDER";
const PARENT: &str = "BIFROST_PARENT_SESSION";
const RELAY: &str = "BIFROST_WORKER_RELAY";
const LIMIT: u64 = 128 * 1024;
const TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Relay {
    stop: mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn required(name: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| BifrostError::Config(format!("Missing {name}")))
}

pub(super) fn start(session: Option<&str>, body: &mut Value) -> Result<Option<Relay>> {
    let Some(session) = session.filter(|s| s.starts_with("mgr-worker:")) else {
        return Ok(None);
    };
    if std::env::var_os(TASK).is_none() {
        return Ok(None);
    }
    let task = required(TASK)?;
    let provider = required(PROVIDER)?;
    let parent = required(PARENT)?;
    if session != format!("mgr-worker:{provider}:{task}") {
        return Err(BifrostError::Config(
            "Remote worker session mismatch".into(),
        ));
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let nonce = uuid::Uuid::new_v4().to_string();
    let relay = format!("{}:{nonce}", listener.local_addr()?.port());
    body["params"] =
        json!({"remoteMailbox":{"task":task,"provider":provider,"parent":parent,"relay":relay}});
    let (stop, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        while matches!(
            rx.recv_timeout(Duration::from_millis(20)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            let Ok((mut socket, _)) = listener.accept() else {
                continue;
            };
            if socket.set_nonblocking(false).is_err()
                || socket.set_read_timeout(Some(TIMEOUT)).is_err()
            {
                continue;
            }
            let mut bytes = Vec::new();
            if (&mut socket).take(LIMIT).read_to_end(&mut bytes).is_err()
                || bytes.len() as u64 >= LIMIT
            {
                continue;
            }
            let Ok(frame) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let msg = &frame["report"];
            if frame["nonce"] != nonce
                || msg["fromTaskId"] != task
                || msg["toSessionKey"] != parent
                || msg["providerId"] != provider
                || msg["fromKind"] != "worker"
            {
                continue;
            }
            let mut out = std::io::stdout().lock();
            if writeln!(out, "BIFROST_REPORT_V1 {msg}")
                .and_then(|()| out.flush())
                .is_ok()
            {
                let _ = socket.write_all(b"1");
            }
        }
    });
    Ok(Some(Relay {
        stop,
        thread: Some(thread),
    }))
}

pub(super) fn forward(body: &Value) -> Result<bool> {
    if std::env::var_os(RELAY).is_none() {
        return Ok(false);
    }
    let invalid = || BifrostError::Config("Invalid remote worker relay or identity".into());
    let endpoint = required(RELAY)?;
    let (port, nonce) = endpoint.split_once(':').ok_or_else(invalid)?;
    let port = port.parse::<u16>().map_err(|_| invalid())?;
    if uuid::Uuid::parse_str(nonce).is_err()
        || body["fromTaskId"] != required(TASK)?
        || body["toSessionKey"] != required(PARENT)?
        || body["providerId"] != required(PROVIDER)?
    {
        return Err(invalid());
    }
    let mut socket = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), TIMEOUT)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    socket.write_all(json!({"nonce":nonce,"report":body}).to_string().as_bytes())?;
    socket.shutdown(Shutdown::Write)?;
    let mut ack = [0];
    socket.read_exact(&mut ack)?;
    if ack != *b"1" {
        return Err(invalid());
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agent_mailbox::{handle_agent_report, AgentReportArgs};

    #[test]
    fn mailbox_relay_is_scoped_to_the_running_worker() {
        const CHILD: &str = "BIFROST_MAILBOX_FIXTURE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "mailbox_relay_is_scoped_to_the_running_worker",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(TASK, "wt_mock")
                .env(PROVIDER, "fs")
                .env(PARENT, "fs:owner")
                .env_remove(RELAY)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let lines = String::from_utf8(output.stdout).unwrap();
            assert_eq!(lines.matches("BIFROST_REPORT_V1 ").count(), 1);
            assert!(lines.contains("fixture-only"));
            return;
        }
        let mut body = json!({});
        assert!(start(None, &mut body).unwrap().is_none());
        assert!(start(Some("mgr-worker:fs:other"), &mut body).is_err());
        let relay = start(Some("mgr-worker:fs:wt_mock"), &mut body)
            .unwrap()
            .unwrap();
        let endpoint = body["params"]["remoteMailbox"]["relay"].as_str().unwrap();
        std::env::set_var(RELAY, endpoint);
        let send = |task: Option<String>| {
            handle_agent_report(
                "127.0.0.1",
                0,
                AgentReportArgs {
                    message: "fixture-only".into(),
                    kind: "progress".into(),
                    topic: None,
                    silent: true,
                    dedupe_key: None,
                    task,
                    parent_session: None,
                    provider: None,
                    raw_json: true,
                },
            )
        };
        assert!(send(Some("wt_other".into())).is_err());
        let port = endpoint.split_once(':').unwrap().0;
        std::env::set_var(RELAY, format!("{port}:{}", uuid::Uuid::new_v4()));
        assert!(send(None).is_err());
        std::env::set_var(RELAY, endpoint);
        send(None).unwrap();
        drop(relay);
        assert!(send(None).is_err());
    }
}
