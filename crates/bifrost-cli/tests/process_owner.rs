#![cfg(unix)]

use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

#[tokio::test]
async fn stdio_processes_exit_on_lost_reader_even_with_inherited_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let check = |worker: bool| async move {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bifrost"));
        if worker {
            cmd.env("BIFROST_WORKER_STARTUP_TOKEN", "owner-test")
                .args(["auxiliary-worker", "--kind", "im_gateway", "--data-dir"])
                .arg(dir)
                .args(["--admin-host", "127.0.0.1", "--admin-port", "0"]);
        } else {
            cmd.args(["mcp", "--mode", "repl"]);
        }
        let mut child = cmd
            .env("BIFROST_DATA_DIR", dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut writer = child.stdin.take().unwrap();
        if !worker {
            writer
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
                .await
                .unwrap();
        }
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        assert!(
            timeout(Duration::from_secs(20), reader.read_line(&mut line))
                .await
                .unwrap()
                .unwrap()
                > 0
        );
        let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
        if worker {
            assert_eq!(reply["type"], "hello");
        } else {
            assert_eq!(reply["id"], 1);
        }
        assert!(child.try_wait().unwrap().is_none());
        #[cfg(target_os = "macos")]
        {
            let mut name = [0u8; 128];
            // SAFETY: proc_name receives a writable buffer of the given length.
            let len = unsafe {
                libc::proc_name(
                    child.id().unwrap() as i32,
                    name.as_mut_ptr().cast(),
                    name.len() as u32,
                )
            };
            assert!(len > 0);
            let expected = if worker {
                "Bifrost Worker im_gateway"
            } else {
                "Bifrost MCP"
            };
            assert_eq!(
                std::ffi::CStr::from_bytes_until_nul(&name)
                    .unwrap()
                    .to_bytes(),
                expected.as_bytes()
            );
        }
        drop(reader);
        let status = timeout(Duration::from_secs(12), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(status.success(), "{status}");
        drop(writer);
    };
    tokio::join!(check(true), check(false));
}

#[tokio::test]
async fn service_follows_its_explicit_owner_and_removes_its_markers() {
    let data = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut host = Command::new("sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut service = Command::new(env!("CARGO_BIN_EXE_bifrost"))
        .env("BIFROST_DATA_DIR", data.path())
        .env("BIFROST_E2E_OWNER_PID", host.id().unwrap().to_string())
        .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
        .env("BIFROST_DISABLE_TRAY", "1")
        .env("BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL", "1")
        .env_remove("BIFROST_DESKTOP_CORE")
        .env_remove("BIFROST_DETACHED_DAEMON_CHILD")
        .args([
            "start",
            "--no-system-proxy",
            "--skip-cert-check",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
        ])
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let marker = data.path().join("runtime.json");
    timeout(Duration::from_secs(25), async {
        while !marker.exists() {
            assert!(service.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(service.try_wait().unwrap().is_none());
    host.kill().await.unwrap();
    assert!(timeout(Duration::from_secs(20), service.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert!(!marker.exists() && !data.path().join("bifrost.pid").exists());
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
}
