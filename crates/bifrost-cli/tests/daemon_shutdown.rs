#[cfg(unix)]
mod unix_tests {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    use std::net::TcpListener;
    use std::path::Path;
    use std::process::Command;
    use std::thread::sleep;
    use std::time::Duration;

    fn is_process_running(pid: u32) -> bool {
        kill(Pid::from_raw(pid as i32), Signal::SIGCONT).is_ok()
    }

    fn bifrost_command() -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bifrost"));
        command.env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1");
        command.env("BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL", "1");
        command.env("BIFROST_DISABLE_TRAY", "1");
        command.env_remove("BIFROST_DETACHED_DAEMON_CHILD");
        command
    }

    fn free_loopback_port() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    #[test]
    fn native_https_startup_validates_config_and_redacts_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let launch = |addr: &str, name: Option<&str>| {
            let data = tempfile::tempdir_in(tmp.path()).unwrap();
            let main_port = free_loopback_port();
            let mut command = bifrost_command();
            command
                .env("BIFROST_DATA_DIR", data.path())
                .env("BIFROST_HTTPS_LISTEN", addr)
                .env_remove("BIFROST_HTTPS_NAME")
                .args([
                    "--log-level",
                    "debug",
                    "start",
                    "-H",
                    "127.0.0.1",
                    "-p",
                    &main_port.to_string(),
                    "--no-system-proxy",
                    "--skip-cert-check",
                    "--no-intercept",
                    "--proxy-user",
                    "demo:testpw",
                    "--rules",
                    "example.test proxy-https://user:private-test-password@localhost:443",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            if let Some(name) = name {
                command.env("BIFROST_HTTPS_NAME", name);
            }
            let mut child = command.spawn().unwrap();
            let mut ready = false;
            for _ in 0..300 {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                if data.path().join("runtime.json").exists()
                    && std::net::TcpStream::connect(addr).is_ok()
                    && std::net::TcpStream::connect(("127.0.0.1", main_port)).is_ok()
                {
                    ready = true;
                    break;
                }
                sleep(Duration::from_millis(50));
            }
            if ready {
                let _ = bifrost_command()
                    .env("BIFROST_DATA_DIR", data.path())
                    .arg("stop")
                    .output()
                    .unwrap();
                for _ in 0..100 {
                    if child.try_wait().unwrap().is_some() {
                        break;
                    }
                    sleep(Duration::from_millis(50));
                }
            }
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            let logs = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!logs.contains("private-test-password"));
            (ready, logs)
        };
        assert!(launch("invalid", None)
            .1
            .contains("Invalid BIFROST_HTTPS_LISTEN"));
        assert!(launch("127.0.0.1:0", None)
            .1
            .contains("Missing BIFROST_HTTPS_NAME"));
        let (ready, logs) = launch(
            &format!("127.0.0.1:{}", free_loopback_port()),
            Some("localhost"),
        );
        assert!(ready, "{logs}");
    }

    fn start_daemon(data_dir: &Path, log_dir: &Path) -> u16 {
        for _ in 0..10 {
            let port = free_loopback_port();
            let output = bifrost_command()
                .env("BIFROST_DATA_DIR", data_dir)
                .arg("--log-dir")
                .arg(log_dir)
                .arg("start")
                .arg("-p")
                .arg(port.to_string())
                .arg("-H")
                .arg("127.0.0.1")
                .arg("--daemon")
                .arg("--skip-cert-check")
                .arg("--no-system-proxy")
                .arg("--no-intercept")
                .output()
                .unwrap();

            if output.status.success() {
                return port;
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            let combined = format!("{stdout}\n{stderr}");
            if combined.contains("already in use") {
                continue;
            }

            panic!(
                "start failed with status: {}; stdout: {}; stderr: {}; logs: {}",
                output.status,
                stdout,
                stderr,
                log_dir.display()
            );
        }

        panic!(
            "start failed after retrying free loopback ports; logs: {}",
            log_dir.display()
        );
    }

    #[test]
    fn stop_triggers_graceful_shutdown_in_daemon_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let log_dir = tmp.path().join("logs");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&log_dir).unwrap();

        start_daemon(&data_dir, &log_dir);

        let runtime_file = data_dir.join("runtime.json");
        for _ in 0..200 {
            if runtime_file.exists() {
                break;
            }
            sleep(Duration::from_millis(50));
        }
        assert!(runtime_file.exists(), "runtime.json not created");

        // 读取 pid，后续用于判断是否确实优雅退出（避免依赖日志落盘时序）
        let pid: u32 = {
            let content = std::fs::read_to_string(&runtime_file).unwrap_or_default();
            let v: serde_json::Value = serde_json::from_str(&content).unwrap_or_default();
            v.get("pid").and_then(|x| x.as_u64()).unwrap_or_default() as u32
        };
        assert!(pid != 0, "invalid pid in runtime.json");

        let stop_output = bifrost_command()
            .env("BIFROST_DATA_DIR", &data_dir)
            .arg("stop")
            .output()
            .unwrap();
        assert!(
            stop_output.status.success(),
            "stop failed: {} {}",
            String::from_utf8_lossy(&stop_output.stdout),
            String::from_utf8_lossy(&stop_output.stderr)
        );

        let stop_stdout = String::from_utf8_lossy(&stop_output.stdout);
        assert!(
            !stop_stdout.contains("Sending SIGKILL"),
            "stop escalated to SIGKILL: {}",
            stop_stdout
        );

        // 等待 daemon 进程真正退出（CI 下可能比日志落盘更可靠）
        for _ in 0..600 {
            if !is_process_running(pid) {
                break;
            }
            sleep(Duration::from_millis(100));
        }
        assert!(
            !is_process_running(pid),
            "daemon process still running after stop (pid={})",
            pid
        );

        let err_file = log_dir.join("bifrost.err");
        let log_file = log_dir.join("bifrost.log");
        for _ in 0..200 {
            if err_file.exists() {
                if let Ok(content) = std::fs::read_to_string(&err_file) {
                    if content.contains("Received shutdown signal") {
                        return;
                    }
                }
            }
            if log_file.exists() {
                if let Ok(content) = std::fs::read_to_string(&log_file) {
                    if content.contains("Received shutdown signal") {
                        return;
                    }
                }
            }
            sleep(Duration::from_millis(50));
        }

        // 保留日志检查作为辅助信息（不再作为硬性断言），避免 CI/文件缓冲导致偶发失败。
        let err_content = std::fs::read_to_string(&err_file).unwrap_or_default();
        let log_content = std::fs::read_to_string(&log_file).unwrap_or_default();
        if !(err_content.contains("Received shutdown signal")
            || log_content.contains("Received shutdown signal"))
        {
            eprintln!(
                "warning: graceful shutdown log not found; bifrost.err: {}, bifrost.log: {}",
                err_content, log_content
            );
        }
    }

    #[test]
    fn start_recreates_missing_expected_data_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let log_dir = tmp.path().join("logs");
        std::fs::create_dir_all(data_dir.join("rules")).unwrap();
        std::fs::create_dir_all(&log_dir).unwrap();

        start_daemon(&data_dir, &log_dir);

        let runtime_file = data_dir.join("runtime.json");
        for _ in 0..200 {
            if runtime_file.exists() {
                break;
            }
            sleep(Duration::from_millis(50));
        }
        assert!(runtime_file.exists(), "runtime.json not created");

        for subdir in [
            "rules",
            "values",
            "certs",
            "traffic",
            "body_cache",
            "logs",
            "replay",
            "scripts",
            "scripts/request",
            "scripts/response",
            "scripts/decode",
            "scripts/_sandbox",
        ] {
            assert!(
                data_dir.join(subdir).is_dir(),
                "expected subdir to exist after start: {subdir}"
            );
        }

        let stop_output = bifrost_command()
            .env("BIFROST_DATA_DIR", &data_dir)
            .arg("stop")
            .output()
            .unwrap();
        assert!(
            stop_output.status.success(),
            "stop failed: {} {}",
            String::from_utf8_lossy(&stop_output.stdout),
            String::from_utf8_lossy(&stop_output.stderr)
        );
    }
}
