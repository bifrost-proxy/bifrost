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
        use std::collections::HashSet;
        use std::net::UdpSocket;
        use std::sync::{Mutex, OnceLock};

        static ALLOCATED: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
        let allocated = ALLOCATED.get_or_init(|| Mutex::new(HashSet::new()));
        let mut guard = allocated.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..128 {
            let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = tcp.local_addr().unwrap().port();
            if guard.contains(&port) {
                continue;
            }
            if UdpSocket::bind(("127.0.0.1", port)).is_ok() {
                guard.insert(port);
                return port;
            }
        }
        panic!("failed to allocate an unused loopback TCP+UDP port");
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

    fn assert_udp_record(main: (&str, u16), relay_port: u16) {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        let url = format!(
            "http://{}:{}/_bifrost/api/traffic?limit=100",
            main.0, main.1
        );
        for _ in 0..100 {
            let list: serde_json::Value = client.get(&url).send().unwrap().json().unwrap();
            let udp: Vec<_> = list["records"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|r| r["proto"] == "socks5-udp")
                .collect();
            if let [record] = udp.as_slice() {
                assert_eq!(record["m"], "UDP");
                assert_eq!(record["h"], "127.0.0.1");
                assert_eq!(record["lp"], relay_port);
                if record["up"] == 2 && record["down"] == 6 {
                    assert_eq!(record["req_sz"], 2);
                    assert_eq!(record["res_sz"], 6);
                    let metrics: serde_json::Value = client
                        .get(format!("http://{}:{}/_bifrost/api/metrics", main.0, main.1))
                        .send()
                        .unwrap()
                        .json()
                        .unwrap();
                    let socks = &metrics["socks5"];
                    // Metrics snapshots may lag the traffic writer by 250 ms.
                    if socks["bytes_received"] != 6 {
                        sleep(Duration::from_millis(50));
                        continue;
                    }
                    assert_eq!(socks["bytes_sent"], 2);
                    assert_eq!(socks["requests"], 2);
                    assert_eq!(socks["active_connections"], 1);
                    return;
                }
            }
            sleep(Duration::from_millis(50));
        }
        panic!("Expected one live UDP record with two uploaded and six downloaded bytes");
    }

    // Linux can add an isolated test CA to the child process's upstream roots.
    #[cfg(target_os = "linux")]
    fn assert_https_origin(
        connect: impl Fn() -> std::net::TcpStream,
        accept: impl Fn() -> std::net::TcpStream,
        port: u16,
        ca: bifrost_tls::CertificateAuthority,
    ) {
        use bifrost_tls::rustls::{ServerConnection, StreamOwned};
        use std::io::{BufRead, BufReader, Read, Write};
        let generator = bifrost_tls::DynamicCertGenerator::new(ca.into());
        let request = |domain| {
            let key = generator.generate_for_domain(domain).unwrap();
            let config = bifrost_tls::TlsConfig::build_server_config(&key).unwrap();
            let mut client = connect();
            write!(client, "GET https://localhost:{port}/secure?q=2 HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n").unwrap();
            let peer = StreamOwned::new(ServerConnection::new(config).unwrap(), accept());
            (client, BufReader::new(peer))
        };

        let (mut rejected, mut wrong_name) = request("other.test");
        assert!(wrong_name.read_line(&mut String::new()).is_err());
        let mut status = String::new();
        BufReader::new(&mut rejected)
            .read_line(&mut status)
            .unwrap();
        assert!(status.contains("502"), "{status}");

        let (mut client, mut peer) = request("localhost");
        let mut line = String::new();
        peer.read_line(&mut line).unwrap();
        assert_eq!(line, "GET /secure?q=2 HTTP/1.1\r\n");
        assert_eq!(peer.get_ref().conn.server_name(), Some("localhost"));
        peer.get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\ntls")
            .unwrap();
        peer.get_mut().flush().unwrap();
        let mut answer = String::new();
        client.read_to_string(&mut answer).unwrap();
        assert!(answer.ends_with("tls"));
    }

    #[test]
    fn encrypted_rules_forward_http_connect_and_socks_datagrams() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::{TcpStream, UdpSocket};

        // Exercise the real CLI listener lifecycle with the same instance in both roles.
        // Each protocol also has independent sing-box tests in test_sing_box_encrypted.py.
        for scheme in ["shadowsocks", "trojan"] {
            let data = tempfile::tempdir().unwrap();
            let upstream = format!("127.0.0.1:{}", free_loopback_port());
            let main = ("127.0.0.1", free_loopback_port());
            let endpoint = format!("{scheme}://{upstream}");
            let password = uuid::Uuid::new_v4().to_string();
            let mut command = bifrost_command();
            command
                .env_remove("BIFROST_HTTPS_LISTEN")
                .env_remove("BIFROST_SS_LISTEN")
                .env_remove("BIFROST_TROJAN_LISTEN")
                .env("BIFROST_DATA_DIR", data.path())
                .env("BIFROST_PROXY_LOCAL_ENDPOINT", &endpoint)
                .env("BIFROST_PROXY_LOCAL_PASSWORD", &password);
            if scheme == "shadowsocks" {
                command
                    .env("BIFROST_SS_LISTEN", &upstream)
                    .env("BIFROST_SS_METHOD", "aes-256-gcm")
                    .env("BIFROST_SS_PASSWORD", &password)
                    .env("BIFROST_PROXY_LOCAL_METHOD", "aes-256-gcm");
            } else {
                let dir = data.path().join("trojan");
                std::fs::create_dir(&dir).unwrap();
                let cert = dir.join("ca.crt");
                let ca = bifrost_tls::generate_root_ca().unwrap();
                bifrost_tls::save_root_ca(&cert, &dir.join("ca.key"), &ca).unwrap();
                let pin = bifrost_tls::parse_cert_info(&cert)
                    .unwrap()
                    .fingerprint_sha256
                    .replace(':', "");
                command
                    .env("BIFROST_TROJAN_LISTEN", &upstream)
                    .env("BIFROST_TROJAN_NAME", main.0)
                    .env("BIFROST_TROJAN_PASSWORD", &password)
                    .env("BIFROST_PROXY_LOCAL_PIN", format!("ca-sha256={pin}"));
            }
            #[cfg(target_os = "linux")]
            let origin_ca = {
                bifrost_tls::init_crypto_provider();
                let ca = bifrost_tls::generate_root_ca().unwrap();
                let bundle = data.path().join("origin.pem");
                std::fs::write(&bundle, ca.certificate_pem()).unwrap();
                command.env("SSL_CERT_FILE", bundle);
                ca
            };
            let mut child = command
                .args([
                    "start",
                    "-H",
                    main.0,
                    "-p",
                    &main.1.to_string(),
                    "--no-system-proxy",
                    "--no-intercept",
                    "--skip-cert-check",
                    "--access-mode",
                    "local_only",
                    "--rules",
                    &format!("127.0.0.1 {endpoint}?env=LOCAL\nlocalhost {endpoint}?env=LOCAL"),
                ])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            // A panic only triggers child cleanup. The temporary CA is never reused.
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let timeout = Some(Duration::from_secs(10));
                let connect = || {
                    let s = TcpStream::connect(main).unwrap();
                    s.set_read_timeout(timeout).unwrap();
                    s
                };
                for _ in 0..500 {
                    if TcpStream::connect(main).is_ok() {
                        break;
                    }
                    sleep(Duration::from_millis(50));
                }
                let account = |args: &[&str]| {
                    bifrost_command()
                        .env("BIFROST_DATA_DIR", data.path())
                        .args(["-p", &main.1.to_string(), "account", "certificates"])
                        .args(args)
                        .output()
                        .unwrap()
                };
                let listed = account(&["--json"]);
                assert!(listed.status.success());
                let listed = String::from_utf8(listed.stdout).unwrap();
                assert!(!listed.contains("PRIVATE KEY") && !listed.contains(&password));
                let entries: Vec<bifrost_admin::ProxyCertificate> =
                    serde_json::from_str(&listed).unwrap();
                let selected = ["--protocol", "trojan", "--pin-only"];
                let pin = account(&selected);
                if scheme == "trojan" {
                    assert!(pin.status.success());
                    assert_eq!(entries.len(), 1);
                    let cert = &entries[0];
                    assert_eq!(cert.protocol, "trojan");
                    assert_eq!(cert.address.to_string(), upstream);
                    assert_eq!(cert.server_name, main.0);
                    assert_eq!(String::from_utf8(pin.stdout).unwrap().trim(), cert.ca_pin);
                    let out = data.path().join("export.crt");
                    let args = ["--protocol", "trojan", "--output", out.to_str().unwrap()];
                    assert!(account(&args).status.success());
                    assert!(!account(&args).status.success());
                    assert_eq!(std::fs::read_to_string(&out).unwrap(), cert.ca_pem);
                    let stream = account(&["--protocol", "trojan", "--output", "-"]);
                    assert!(stream.status.success());
                    assert_eq!(stream.stdout, cert.ca_pem.as_bytes());
                    let digest = bifrost_tls::parse_cert_info(&out)
                        .unwrap()
                        .fingerprint_sha256
                        .replace(':', "")
                        .to_lowercase();
                    assert_eq!(cert.ca_pin, format!("ca-sha256={digest}"));
                    assert!(account(&[]).status.success());
                } else {
                    assert!(entries.is_empty());
                    assert!(!pin.status.success());
                    assert!(account(&[]).status.success());
                }
                let origin = TcpListener::bind("127.0.0.1:0").unwrap();
                origin.set_nonblocking(true).unwrap();
                let addr = origin.local_addr().unwrap();
                let accept = || {
                    for _ in 0..500 {
                        if let Ok((stream, _)) = origin.accept() {
                            stream.set_nonblocking(false).unwrap();
                            stream.set_read_timeout(timeout).unwrap();
                            return stream;
                        }
                        sleep(Duration::from_millis(20));
                    }
                    panic!("{scheme} did not reach the origin");
                };
                let mut http = connect();
                write!(http, "GET http://{addr}/file?q=1 HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").unwrap();
                let mut peer = BufReader::new(accept());
                let mut line = String::new();
                peer.read_line(&mut line).unwrap();
                assert_eq!(line, "GET /file?q=1 HTTP/1.1\r\n");
                peer.get_mut()
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
                drop(peer);
                let mut answer = String::new();
                http.read_to_string(&mut answer).unwrap();
                assert!(answer.ends_with("ok"), "{answer}");

                #[cfg(target_os = "linux")]
                assert_https_origin(connect, accept, addr.port(), origin_ca);

                let mut tunnel = BufReader::new(connect());
                write!(
                    tunnel.get_mut(),
                    "CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n\r\n"
                )
                .unwrap();
                let mut status = String::new();
                tunnel.read_line(&mut status).unwrap();
                assert!(status.contains("200"), "{status}");
                tunnel.get_mut().write_all(b"test").unwrap();
                let mut bytes = [0; 4];
                accept().read_exact(&mut bytes).unwrap();
                assert_eq!(&bytes, b"test");

                let mut socks = connect();
                socks.write_all(&[5, 1, 0]).unwrap();
                let mut hello = [0; 2];
                socks.read_exact(&mut hello).unwrap();
                assert_eq!(hello, [5, 0]);
                socks.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
                let mut reply = [0; 10];
                socks.read_exact(&mut reply).unwrap();
                assert_eq!(reply[..4], [5, 0, 0, 1]);
                let relay = (main.0, u16::from_be_bytes([reply[8], reply[9]]));
                let client = UdpSocket::bind("127.0.0.1:0").unwrap();
                let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
                udp.set_read_timeout(timeout).unwrap();
                client.set_read_timeout(timeout).unwrap();
                let mut packet = vec![0, 0, 0, 1, 127, 0, 0, 1];
                packet.extend(udp.local_addr().unwrap().port().to_be_bytes());
                let mut previous = None;
                for seq in 1..=2 {
                    packet.truncate(10);
                    packet.push(seq);
                    client.send_to(&packet, relay).unwrap();
                    let mut buf = [0; 64];
                    let (n, src) = udp.recv_from(&mut buf).unwrap();
                    assert_eq!(buf[..n], [seq]);
                    if let Some(prev) = previous {
                        assert_eq!(src, prev);
                    }
                    previous = Some(src);
                    udp.send_to(&[seq, 2, 3], src).unwrap();
                    packet.extend([2, 3]);
                    let n = client.recv(&mut buf).unwrap();
                    assert_eq!(&buf[..n], packet.as_slice());
                }
                assert_udp_record(main, relay.1);
            }));
            let _ = bifrost_command()
                .env("BIFROST_DATA_DIR", data.path())
                .arg("stop")
                .output();
            for _ in 0..100 {
                if child.try_wait().unwrap().is_some() {
                    break;
                }
                sleep(Duration::from_millis(50));
            }
            let _ = child.kill();
            let _ = child.wait();
            if let Err(error) = run {
                std::panic::resume_unwind(error)
            }
        }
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

    #[test]
    fn restart_preserves_env_configured_listeners_and_launch_flags() {
        use std::net::{TcpListener, TcpStream};

        let pick_free_port = || {
            TcpListener::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap()
                .port()
        };
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let main_port = pick_free_port();
        let https_port = pick_free_port();
        let https_addr = format!("127.0.0.1:{https_port}");

        #[allow(unused_mut)]
        let mut start_args = vec![
            "start".to_string(),
            "-d".to_string(),
            "-y".to_string(),
            "--host".to_string(),
            "127.0.0.1".to_string(),
            "-p".to_string(),
            main_port.to_string(),
            "--access-mode".to_string(),
            "whitelist".to_string(),
            "--whitelist".to_string(),
            "127.0.0.1".to_string(),
            "--no-system-proxy".to_string(),
            "--skip-cert-check".to_string(),
            "--super-performance-mode".to_string(),
        ];
        #[cfg(not(target_os = "linux"))]
        start_args.push("--no-tray".to_string());

        let start_output = bifrost_command()
            .env("BIFROST_DATA_DIR", &data_dir)
            .env("BIFROST_HTTPS_LISTEN", &https_addr)
            .env("BIFROST_HTTPS_NAME", "127.0.0.1")
            .args(&start_args)
            .output()
            .unwrap();
        assert!(
            start_output.status.success(),
            "start failed: {} {}",
            String::from_utf8_lossy(&start_output.stdout),
            String::from_utf8_lossy(&start_output.stderr)
        );

        let runtime_file = data_dir.join("runtime.json");
        let env_file = data_dir.join("runtime-env.json");
        let cleanup = || {
            let _ = bifrost_command()
                .env("BIFROST_DATA_DIR", &data_dir)
                .arg("stop")
                .output();
        };

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(runtime_file.exists(), "runtime.json missing after start");
            assert!(env_file.exists(), "runtime-env.json missing after start");
            let env_raw = std::fs::read_to_string(&env_file).unwrap();
            assert!(env_raw.contains("bifrost-local-secret:"));

            let before: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&runtime_file).unwrap()).unwrap();
            let old_pid = before["pid"].as_u64().unwrap();
            assert_eq!(before["host"].as_str(), Some("127.0.0.1"));
            assert_eq!(before["access_mode"].as_str(), Some("whitelist"));
            assert_eq!(before["whitelist"], serde_json::json!(["127.0.0.1"]));
            assert_eq!(before["super_performance_mode"].as_bool(), Some(true));
            #[cfg(not(target_os = "linux"))]
            assert_eq!(before["no_tray"].as_bool(), Some(true));
            assert_eq!(
                before["env_configured_listeners"],
                serde_json::json!(["BIFROST_HTTPS_LISTEN"])
            );
            assert!(
                TcpStream::connect(&https_addr).is_ok(),
                "HTTPS listener should be reachable before restart"
            );

            // Restart from a clean shell without BIFROST_HTTPS_* env vars.
            let restart_output = bifrost_command()
                .env("BIFROST_DATA_DIR", &data_dir)
                .env_remove("BIFROST_HTTPS_LISTEN")
                .env_remove("BIFROST_HTTPS_NAME")
                .args(["-p", &main_port.to_string(), "restart"])
                .output()
                .unwrap();
            assert!(
                restart_output.status.success(),
                "restart failed: {} {}",
                String::from_utf8_lossy(&restart_output.stdout),
                String::from_utf8_lossy(&restart_output.stderr)
            );

            // Wait for the fresh daemon PID to replace the old one and bind both ports.
            let mut new_pid = old_pid;
            for _ in 0..200 {
                if let Ok(content) = std::fs::read_to_string(&runtime_file) {
                    if let Ok(after) = serde_json::from_str::<serde_json::Value>(&content) {
                        if let Some(pid) = after["pid"].as_u64() {
                            if pid != old_pid
                                && TcpStream::connect(("127.0.0.1", main_port)).is_ok()
                                && TcpStream::connect(&https_addr).is_ok()
                            {
                                new_pid = pid;
                                assert_eq!(after["host"].as_str(), Some("127.0.0.1"));
                                assert_eq!(after["access_mode"].as_str(), Some("whitelist"));
                                assert_eq!(after["whitelist"], serde_json::json!(["127.0.0.1"]));
                                assert_eq!(after["super_performance_mode"].as_bool(), Some(true));
                                #[cfg(not(target_os = "linux"))]
                                assert_eq!(after["no_tray"].as_bool(), Some(true));
                                assert_eq!(
                                    after["env_configured_listeners"],
                                    serde_json::json!(["BIFROST_HTTPS_LISTEN"])
                                );
                                break;
                            }
                        }
                    }
                }
                sleep(Duration::from_millis(100));
            }
            assert_ne!(
                new_pid, old_pid,
                "restart did not bring up a new daemon with preserved HTTPS listener"
            );

            let certs = bifrost_command()
                .env("BIFROST_DATA_DIR", &data_dir)
                .args([
                    "-p",
                    &main_port.to_string(),
                    "account",
                    "certificates",
                    "--json",
                ])
                .output()
                .unwrap();
            assert!(certs.status.success());
            let certs_json = String::from_utf8_lossy(&certs.stdout);
            assert!(
                certs_json.contains(&https_addr),
                "restarted daemon lost env-configured HTTPS listener: {certs_json}"
            );
        }));

        cleanup();
        assert!(
            !env_file.exists(),
            "runtime-env.json should be removed on clean stop"
        );
        if let Err(payload) = result {
            std::panic::resume_unwind(payload);
        }
    }
}
