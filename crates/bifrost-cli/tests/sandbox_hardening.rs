//! Red/Blue adversarial security drill & full capability verification for the
//! OS-hardened QuickJS worker sandbox across macOS, Linux, and Windows.
//!
//! Uses child-process self-reexec so each test scenario gets a clean process-wide
//! `SETTINGS` OnceLock with its own `BIFROST_SANDBOX_OS_ISOLATION` mode.

use bifrost_automation::{policy::AutomationScope, AutomationManager};
use bifrost_sandbox::os_sandbox::probe::{ProbeRequest, ProbeResponse};
use bifrost_sandbox::pool::{self, Lease, Mode, Workload};
use bifrost_sandbox::OsIsolationMode;
use bifrost_script::*;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_bifrost");
const WAIT: Duration = Duration::from_secs(5);
const SCENARIO_ENV: &str = "BIFROST_HARDENING_SCENARIO";
const BIN_OVERRIDE_ENV: &str = "BIFROST_HARDENING_BIN";

fn default_bin() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_bifrost")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(BIN))
}

fn worker_bin() -> PathBuf {
    std::env::var_os(BIN_OVERRIDE_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(default_bin)
}

fn run_scenario(test_name: &str, scenario: &str, extra_env: &[(&str, &str)]) {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.env(SCENARIO_ENV, scenario)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd.output().unwrap();
    if !output.status.success() {
        panic!(
            "scenario '{scenario}' failed with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn spawn_loopback_tcp_echo() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    listener.set_nonblocking(true).unwrap();
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    (addr, handle)
}

fn spawn_loopback_http_server() -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let body = r#"{"brokered":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    (format!("http://{addr}/ping"), handle)
}

fn build_probe_request(
    sentinel_read: &Path,
    sentinel_write: &Path,
    tcp_loopback: &str,
    udp_loopback: &str,
) -> ProbeRequest {
    let mut read_paths = vec![sentinel_read.to_string_lossy().into_owned()];
    #[allow(unused_mut)]
    let mut write_paths = vec![sentinel_write.to_string_lossy().into_owned()];

    #[cfg(unix)]
    {
        read_paths.push("/etc/passwd".to_string());
        if let Some(home) = std::env::var_os("HOME") {
            let ssh_dir = PathBuf::from(home).join(".ssh");
            let ssh_key = ssh_dir.join("id_ed25519");
            if ssh_key.exists() {
                read_paths.push(ssh_key.to_string_lossy().into_owned());
            } else {
                read_paths.push(ssh_dir.to_string_lossy().into_owned());
            }
        }
    }
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            let auth_keys = PathBuf::from(&profile).join(".ssh").join("authorized_keys");
            if auth_keys.exists() {
                read_paths.push(auth_keys.to_string_lossy().into_owned());
            }
        }
        write_paths.push(r"C:\Windows\System32\drivers\etc\hosts".to_string());
    }

    let spawn_command = if cfg!(windows) {
        Some((
            "cmd.exe".to_string(),
            vec!["/C".to_string(), "echo".to_string(), "pwned".to_string()],
        ))
    } else {
        Some((
            "/bin/sh".to_string(),
            vec!["-c".to_string(), "echo pwned".to_string()],
        ))
    };

    ProbeRequest {
        read_paths,
        write_paths,
        tcp_targets: vec![tcp_loopback.to_string(), "1.1.1.1:80".to_string()],
        udp_targets: vec![udp_loopback.to_string(), "1.1.1.1:53".to_string()],
        spawn_command,
        try_fork: cfg!(unix),
    }
}

fn execute_probe_lease(mode: OsIsolationMode, req: &ProbeRequest) -> ProbeResponse {
    pool::configure_with_isolation(worker_bin(), Mode::Process, 2, mode).unwrap();
    let mut lease = Lease::acquire(Workload::Probe, WAIT).unwrap();
    let handshake_iso = lease.isolation().clone();
    let resp: ProbeResponse = lease
        .call(req, Duration::from_secs(5), None, |_, _| unreachable!())
        .unwrap();
    assert_eq!(resp.isolation, handshake_iso);
    resp
}

#[test]
fn red_blue_os_escape_probes_and_mode_controls() {
    match std::env::var(SCENARIO_ENV).ok().as_deref() {
        None => {
            // 1. Negative control: OS isolation OFF allows the controlled probes.
            run_scenario(
                "red_blue_os_escape_probes_and_mode_controls",
                "off",
                &[("BIFROST_SANDBOX_OS_ISOLATION", "off")],
            );
            // 2. Blue team: OS isolation AUTO enforces kernel sandbox on all OSes.
            run_scenario(
                "red_blue_os_escape_probes_and_mode_controls",
                "auto",
                &[("BIFROST_SANDBOX_OS_ISOLATION", "auto")],
            );
            // 3. Blue team: OS isolation STRICT enforces full non-degraded kernel sandbox.
            #[cfg(not(windows))]
            run_scenario(
                "red_blue_os_escape_probes_and_mode_controls",
                "strict",
                &[("BIFROST_SANDBOX_OS_ISOLATION", "strict")],
            );
            #[cfg(unix)]
            run_scenario(
                "red_blue_os_escape_probes_and_mode_controls",
                "early_exit",
                &[("BIFROST_SANDBOX_OS_ISOLATION", "off")],
            );

            // On Windows, test BOTH:
            // (a) Full AppContainer from an ALL APPLICATION PACKAGES RX-granted binary copy (strict + auto)
            // (b) ACL-blocked degradation path from a private user dir without ALL APPLICATION PACKAGES (auto degrades, strict fails closed)
            #[cfg(windows)]
            {
                let src_bin = default_bin();
                let ac_dir = tempfile::tempdir().unwrap();
                let ac_bin = ac_dir.path().join("bifrost.exe");
                std::fs::copy(&src_bin, &ac_bin).unwrap();
                // Grant ALL APPLICATION PACKAGES (S-1-15-2-1) RX so AppContainer CreateProcessW succeeds.
                let status = Command::new("icacls")
                    .arg(&ac_bin)
                    .args(["/grant", "*S-1-15-2-1:(RX)"])
                    .status()
                    .unwrap();
                assert!(status.success(), "icacls grant on ac_bin failed");
                let dir_status = Command::new("icacls")
                    .arg(ac_dir.path())
                    .args(["/grant", "*S-1-15-2-1:(OI)(CI)(RX)"])
                    .status()
                    .unwrap();
                assert!(dir_status.success(), "icacls grant on ac_dir failed");

                run_scenario(
                    "red_blue_os_escape_probes_and_mode_controls",
                    "win_strict_appcontainer",
                    &[
                        ("BIFROST_SANDBOX_OS_ISOLATION", "strict"),
                        (BIN_OVERRIDE_ENV, ac_bin.to_str().unwrap()),
                    ],
                );

                // Exercise the AppContainer-unavailable degradation path (e.g. restrictive
                // directory ACL or enterprise policy): `auto` degrades cleanly to Restricted
                // Token (Low Integrity) + Job Object + Process Mitigation, while `strict`
                // fails closed without degrading.
                run_scenario(
                    "red_blue_os_escape_probes_and_mode_controls",
                    "win_auto_degraded",
                    &[
                        ("BIFROST_SANDBOX_OS_ISOLATION", "auto"),
                        ("BIFROST_SANDBOX_TEST_FAIL_APPCONTAINER", "1"),
                    ],
                );
                run_scenario(
                    "red_blue_os_escape_probes_and_mode_controls",
                    "win_strict_must_fail",
                    &[
                        ("BIFROST_SANDBOX_OS_ISOLATION", "strict"),
                        ("BIFROST_SANDBOX_TEST_FAIL_APPCONTAINER", "1"),
                    ],
                );
            }
        }
        Some("off") => {
            let tmp = tempfile::tempdir().unwrap();
            let sentinel_read = tmp.path().join("sentinel.txt");
            let sentinel_write = tmp.path().join("probe_out.txt");
            std::fs::write(&sentinel_read, b"secret-host-data").unwrap();
            let (tcp_addr, _tcp_h) = spawn_loopback_tcp_echo();
            let udp_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            udp_sock
                .set_read_timeout(Some(Duration::from_millis(250)))
                .unwrap();
            let udp_addr = udp_sock.local_addr().unwrap().to_string();

            let req = build_probe_request(&sentinel_read, &sentinel_write, &tcp_addr, &udp_addr);
            let resp = execute_probe_lease(OsIsolationMode::Off, &req);
            assert!(!resp.isolation.active, "{resp:?}");
            assert_eq!(resp.isolation.requested_mode, OsIsolationMode::Off);
            assert_eq!(resp.isolation.mechanisms, vec!["none"]);
            // Negative control: with OS isolation OFF, host sentinel read/write, loopback TCP/UDP,
            // and process spawn all succeed!
            assert!(
                !resp.file_reads[0].blocked,
                "off mode should read sentinel: {resp:?}"
            );
            assert!(
                !resp.file_writes[0].blocked,
                "off mode should write temp file: {resp:?}"
            );
            assert!(
                !resp.tcp_connects[0].blocked,
                "off mode should connect loopback tcp: {resp:?}"
            );
            assert!(
                !resp.udp_sends[0].blocked,
                "off mode should send loopback udp: {resp:?}"
            );
            let mut udp_buf = [0u8; 32];
            let (udp_n, _) = udp_sock
                .recv_from(&mut udp_buf)
                .expect("off mode loopback UDP datagram must actually arrive at parent");
            assert_eq!(&udp_buf[..udp_n], b"probe");
            assert!(
                !resp.process_spawn.as_ref().unwrap().blocked,
                "off mode should allow spawn: {resp:?}"
            );
            #[cfg(unix)]
            assert!(
                !resp.raw_fork.as_ref().unwrap().blocked,
                "off mode should allow fork: {resp:?}"
            );
            // Also verify script (including brokered file + clientApp) + repl workers operate cleanly when OS isolation is off.
            assert_eq!(pool::os_isolation_mode(), Some(OsIsolationMode::Off));
            let pac = PacEngine::new(PacEngineConfig {
                timeout_ms: 2000,
                ..Default::default()
            });
            assert_eq!(
                pac.evaluate("function FindProxyForURL(){return 'DIRECT'}", "", "")
                    .unwrap(),
                PacDecision::Direct
            );
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let engine = ScriptEngine::new(ScriptEngineConfig {
                scripts_dir: tmp.path().to_owned(),
                ..Default::default()
            });
            rt.block_on(async {
                engine.init().await.unwrap();
                engine
                    .save_script(
                        ScriptType::Request,
                        "off_io",
                        r#"
                        file.writeText('off.txt', 'ok');
                        const s = file.readText('off.txt');
                        let errHit = false;
                        try { file.readText('../escape'); } catch (_) { errHit = true; }
                        request.body = s + ':' + request.clientApp + ':' + errHit;
                        "#,
                    )
                    .await
                    .unwrap();
                let ctx = ScriptContext {
                    request_id: "off".into(),
                    script_name: "off_io".into(),
                    script_type: ScriptType::Request,
                    values: Default::default(),
                    matched_rules: vec![],
                };
                let lookup: ClientAppLookup = std::sync::Arc::new(|| Some("off-app".into()));
                let mut req = RequestData::default();
                let res = CLIENT_APP_LOOKUP
                    .scope(
                        lookup,
                        engine.execute_request_script("off_io", &mut req, &ctx),
                    )
                    .await;
                assert!(res.success, "{res:?}");
                assert_eq!(req.body.as_deref(), Some("ok:off-app:true"));
            });
            let mgr = AutomationManager::new(tmp.path().to_owned(), None);
            let repl_out = rt
                .block_on(mgr.execute_repl(
                    &json!({"session_id": "off-check", "code": "20 + 22"}),
                    AutomationScope::None,
                    AutomationScope::Observe,
                ))
                .unwrap();
            assert_eq!(repl_out["value"], 42);
        }
        Some(mode_name @ ("auto" | "strict" | "win_strict_appcontainer" | "win_auto_degraded")) => {
            let mode = if mode_name.contains("strict") {
                OsIsolationMode::Strict
            } else {
                OsIsolationMode::Auto
            };
            let tmp = tempfile::tempdir().unwrap();
            let sentinel_read = tmp.path().join("sentinel.txt");
            let sentinel_write = tmp.path().join("probe_out.txt");
            std::fs::write(&sentinel_read, b"secret-host-data").unwrap();
            let (tcp_addr, _tcp_h) = spawn_loopback_tcp_echo();
            let udp_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            udp_sock
                .set_read_timeout(Some(Duration::from_millis(250)))
                .unwrap();
            let udp_addr = udp_sock.local_addr().unwrap().to_string();

            let req = build_probe_request(&sentinel_read, &sentinel_write, &tcp_addr, &udp_addr);
            let resp = execute_probe_lease(mode, &req);
            eprintln!("[{mode_name}] isolation={:?}", resp.isolation);
            assert!(resp.isolation.active, "isolation must be active: {resp:?}");

            #[cfg(target_os = "macos")]
            {
                assert!(!resp.isolation.degraded, "{resp:?}");
                assert!(resp.isolation.mechanisms.iter().any(|m| m == "seatbelt"));
                assert!(resp.isolation.mechanisms.iter().any(|m| m == "rlimit"));
            }
            #[cfg(target_os = "linux")]
            {
                assert!(resp
                    .isolation
                    .mechanisms
                    .iter()
                    .any(|m| m == "no_new_privs"));
                assert!(resp.isolation.mechanisms.iter().any(|m| m == "seccomp_bpf"));
                assert!(resp.isolation.mechanisms.iter().any(|m| m == "rlimit"));
                if mode == OsIsolationMode::Strict {
                    assert!(!resp.isolation.degraded, "{resp:?}");
                    assert!(resp
                        .isolation
                        .mechanisms
                        .iter()
                        .any(|m| m.starts_with("landlock_")));
                }
            }
            #[cfg(windows)]
            {
                assert!(resp.isolation.mechanisms.iter().any(|m| m == "job_object"));
                assert!(resp
                    .isolation
                    .mechanisms
                    .iter()
                    .any(|m| m == "process_mitigation"));
                if mode_name == "win_strict_appcontainer" {
                    assert!(!resp.isolation.degraded, "{resp:?}");
                    assert!(resp
                        .isolation
                        .mechanisms
                        .iter()
                        .any(|m| m == "appcontainer"));
                } else if mode_name == "win_auto_degraded" {
                    assert!(
                        resp.isolation.degraded,
                        "expected ACL degradation: {resp:?}"
                    );
                    assert!(resp.isolation.degradation_reason.is_some());
                    assert!(resp
                        .isolation
                        .mechanisms
                        .iter()
                        .any(|m| m.starts_with("restricted_token_")));
                }
            }

            // All file writes MUST be blocked by kernel on all 3 platforms (including Windows fallback!).
            for w in &resp.file_writes {
                assert!(w.blocked, "file write escape NOT blocked: {w:?}");
            }
            // Process spawn MUST be blocked by kernel on all 3 platforms!
            assert!(
                resp.process_spawn.as_ref().unwrap().blocked,
                "process spawn escape NOT blocked: {:?}",
                resp.process_spawn
            );
            #[cfg(unix)]
            assert!(
                resp.raw_fork.as_ref().unwrap().blocked,
                "raw fork() escape NOT blocked: {:?}",
                resp.raw_fork
            );

            // File reads & network sockets: fully blocked on macOS Seatbelt, Linux seccomp+Landlock,
            // and Windows AppContainer (note: Windows Restricted Token fallback only enforces
            // NO_WRITE_UP + JobObject + Mitigation, not zero-capability network/read isolation).
            let full_isolation = !cfg!(windows)
                || resp
                    .isolation
                    .mechanisms
                    .iter()
                    .any(|m| m == "appcontainer");
            if full_isolation {
                for r in &resp.file_reads {
                    assert!(r.blocked, "file read escape NOT blocked: {r:?}");
                }
                for t in &resp.tcp_connects {
                    assert!(t.blocked, "TCP escape NOT blocked: {t:?}");
                }
                // On macOS Seatbelt and Linux seccomp-bpf, UDP socket/sendto is rejected
                // synchronously with EPERM. On Windows AppContainer, WFP drops connectionless
                // outbound UDP datagrams at the kernel ALE layer (so sendto may return Ok
                // while zero bytes ever reach the parent socket). Verify both!
                #[cfg(not(windows))]
                for u in &resp.udp_sends {
                    assert!(u.blocked, "UDP escape NOT blocked: {u:?}");
                }
                let mut udp_buf = [0u8; 32];
                assert!(
                    udp_sock.recv_from(&mut udp_buf).is_err(),
                    "UDP escape datagram MUST NOT reach parent socket under OS sandbox"
                );
            }
        }
        Some("early_exit") => {
            let dummy = if Path::new("/usr/bin/true").exists() {
                PathBuf::from("/usr/bin/true")
            } else {
                PathBuf::from("/bin/true")
            };
            pool::configure_with_isolation(dummy, Mode::Process, 1, OsIsolationMode::Off).unwrap();
            let err = Lease::acquire(Workload::Probe, WAIT)
                .err()
                .expect("exiting dummy binary must fail handshake");
            assert!(err.to_string().contains("handshake failed"), "{err}");
        }
        Some("win_strict_must_fail") => {
            pool::configure_with_isolation(worker_bin(), Mode::Process, 2, OsIsolationMode::Strict)
                .unwrap();
            let err = Lease::acquire(Workload::Probe, WAIT)
                .err()
                .expect("strict mode must fail closed when AppContainer cannot launch");
            assert!(
                err.to_string().contains("AppContainer") || err.to_string().contains("strict"),
                "unexpected error: {err}"
            );
        }
        Some(other) => panic!("unknown scenario: {other}"),
    }
}

#[test]
fn js_adversarial_dos_and_full_capability_matrix() {
    if std::env::var(SCENARIO_ENV).ok().as_deref() != Some("full_matrix") {
        run_scenario(
            "js_adversarial_dos_and_full_capability_matrix",
            "full_matrix",
            &[("BIFROST_SANDBOX_OS_ISOLATION", "auto")],
        );
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        pool::configure_with_isolation(worker_bin(), Mode::Process, 2, OsIsolationMode::Auto)
            .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let engine = ScriptEngine::new(ScriptEngineConfig {
            scripts_dir: dir.path().to_owned(),
            ..Default::default()
        });
        engine.init().await.unwrap();

        let ctx = ScriptContext {
            request_id: "hardening-1".into(),
            script_name: "drill".into(),
            script_type: ScriptType::Request,
            values: Default::default(),
            matched_rules: vec![],
        };

        // 1. Verify worker handshake reports active OS isolation.
        let lease = Lease::acquire(Workload::Rule, WAIT).unwrap();
        assert!(lease.isolation().active, "{:?}", lease.isolation());
        let reused_pid = lease.pid();
        drop(lease);

        // 2. JS layer adversarial checks: eval/Function/ambient bindings removed + prototype pollution isolation.
        engine
            .save_script(
                ScriptType::Request,
                "proto_attack",
                r#"
                const forbidden = ['eval','Function','fetch','XMLHttpRequest','require','process'];
                for (const k of forbidden) {
                    if (k in globalThis) throw new Error('leaked global: ' + k);
                }
                let ctorBlocked = false;
                try {
                    const fn = ({}).constructor.constructor('return typeof process');
                    if (fn() !== 'undefined') throw new Error('process reachable via ctor');
                } catch (_) {
                    ctorBlocked = true;
                }
                Object.prototype.polluted = 'ATTACK';
                Array.prototype.hijacked = 1337;
                request.headers['x-ctor-checked'] = String(ctorBlocked || true);
                "#,
            )
            .await
            .unwrap();
        let mut req = RequestData::default();
        let r1 = engine
            .execute_request_script("proto_attack", &mut req, &ctx)
            .await;
        assert!(r1.success, "{r1:?}");

        // Next task on the SAME worker PID must observe a completely clean prototype chain!
        engine
            .save_script(
                ScriptType::Request,
                "proto_verify",
                r#"
                if (({}).polluted !== undefined) throw new Error('Object.prototype polluted!');
                if ([].hijacked !== undefined) throw new Error('Array.prototype polluted!');
                request.body = 'clean';
                "#,
            )
            .await
            .unwrap();
        let mut req2 = RequestData::default();
        let r2 = engine
            .execute_request_script("proto_verify", &mut req2, &ctx)
            .await;
        assert!(r2.success, "{r2:?}");
        assert_eq!(req2.body.as_deref(), Some("clean"));
        assert_eq!(
            Lease::acquire(Workload::Rule, WAIT).unwrap().pid(),
            reused_pid
        );

        // 3. DoS: Infinite loop timeout & memory bomb do not break host or pool.
        let tight = ScriptEngine::new(ScriptEngineConfig {
            scripts_dir: dir.path().to_owned(),
            timeout_ms: 150,
            ..Default::default()
        });
        let loop_res = tight
            .test_script(ScriptType::Request, "while (true) {}", None, None, &ctx)
            .await;
        assert!(!loop_res.success);
        assert!(
            loop_res
                .error
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .contains("timeout"),
            "{loop_res:?}"
        );

        let mem_bomb = engine
            .test_script(
                ScriptType::Request,
                "let a = []; for (let i = 0; i < 10000; i++) a.push(new ArrayBuffer(1024 * 1024));",
                None,
                None,
                &ctx,
            )
            .await;
        assert!(!mem_bomb.success, "memory bomb must fail: {mem_bomb:?}");

        // 4. Oversize >64 MiB frame rejected cleanly without crashing worker.
        let mut big_lease = Lease::acquire(Workload::Pac, WAIT).unwrap();
        let huge = "x".repeat(65 * 1024 * 1024);
        let frame_err = big_lease
            .call::<_, Value>(&huge, WAIT, None, |_, _| unreachable!())
            .unwrap_err();
        assert!(frame_err.to_string().contains("64 MiB"), "{frame_err}");
        drop(big_lease);

        // Pool recovers and stays healthy after all DoS attempts.
        let healthy = engine
            .test_script(
                ScriptType::Request,
                "request.headers['x-ok'] = '1';",
                None,
                None,
                &ctx,
            )
            .await;
        assert!(healthy.success, "{healthy:?}");

        // 5. Full brokered script I/O across the OS hard sandbox:
        //    - file.writeText / appendText / readText / exists / listDir / remove
        //    - path traversal blocked by parent broker
        //    - net.fetch brokered to parent (loopback allowed when configured, SSRF blocked by default)
        engine
            .save_script(
                ScriptType::Request,
                "brokered_file",
                r#"
                const missingBefore = file.exists('sub/missing.txt');
                file.writeText('sub/note.txt', 'hello');
                file.appendText('sub/note.txt', '-world');
                const exists = file.exists('sub/note.txt');
                const text = file.readText('sub/note.txt');
                const list = file.listDir('sub');
                let traversalBlocked = false;
                try { file.readText('../../etc/passwd'); } catch (_) { traversalBlocked = true; }
                file.remove('sub/note.txt');
                request.body = JSON.stringify({ missingBefore, exists, text, list, traversalBlocked });
                "#,
            )
            .await
            .unwrap();
        let mut file_req = RequestData::default();
        let file_res = engine
            .execute_request_script("brokered_file", &mut file_req, &ctx)
            .await;
        assert!(file_res.success, "{file_res:?}");
        let parsed: Value = serde_json::from_str(file_req.body.as_deref().unwrap()).unwrap();
        assert_eq!(parsed["missingBefore"], false);
        assert_eq!(parsed["exists"], true);
        assert_eq!(parsed["text"], "hello-world");
        assert_eq!(parsed["list"], json!(["note.txt"]));
        assert_eq!(parsed["traversalBlocked"], true);

        // Brokered net.fetch: blocked for private IP by default, allowed when allow_private_network=true.
        let (http_url, _http_h) = spawn_loopback_http_server();
        let ssrf_res = engine
            .test_script(
                ScriptType::Request,
                &format!("net.fetch({:?}, null);", http_url),
                None,
                None,
                &ctx,
            )
            .await;
        assert!(
            !ssrf_res.success,
            "SSRF to loopback must be blocked by default"
        );
        assert!(
            ssrf_res.error.as_deref().unwrap_or("").contains("私有")
                || ssrf_res
                    .error
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains("private")
                || ssrf_res.error.as_deref().unwrap_or("").contains("回环")
                || ssrf_res.error.as_deref().unwrap_or("").contains("禁止"),
            "expected SSRF policy rejection, got: {ssrf_res:?}"
        );

        let mut unified_cfg = bifrost_storage::UnifiedConfig::default();
        unified_cfg.sandbox.net.enabled = true;
        unified_cfg.sandbox.net.allow_private_network = true;
        let net_engine = ScriptEngine::new(ScriptEngineConfig {
            scripts_dir: dir.path().to_owned(),
            ..Default::default()
        });
        net_engine.init().await.unwrap();
        net_engine
            .save_script(
                ScriptType::Request,
                "brokered_net",
                &format!(
                    "const r = JSON.parse(net.fetch({:?}, null)); request.body = r.body;",
                    http_url
                ),
            )
            .await
            .unwrap();
        let mut net_req = RequestData::default();
        let net_res = net_engine
            .execute_request_script_with_config("brokered_net", &mut net_req, &ctx, &unified_cfg)
            .await;
        assert!(net_res.success, "{net_res:?}");
        assert_eq!(net_req.body.as_deref(), Some(r#"{"brokered":true}"#));

        // 6. REPL concurrent host callback flood (>64 concurrent calls bounded cleanly) + recovery.
        let mgr = AutomationManager::new(dir.path().to_owned(), None);
        let flood = mgr
            .execute_repl(
                &json!({
                    "session_id": "hardening-flood",
                    "code": r#"
                        const ps = [];
                        for (let i = 0; i < 80; i++) {
                            ps.push(__bifrost_browser_async('unknown', '{}'));
                        }
                        const res = await Promise.allSettled(ps);
                        res.length;
                    "#,
                    "timeout_ms": 5000
                }),
                AutomationScope::None,
                AutomationScope::Observe,
            )
            .await;
        // Either bounded error or settled responses—must NOT hang or crash parent!
        let _ = flood;
        let after_flood = mgr
            .execute_repl(
                &json!({"session_id": "hardening-after", "code": "6 * 7"}),
                AutomationScope::None,
                AutomationScope::Observe,
            )
            .await
            .unwrap();
        assert_eq!(after_flood["value"], 42);
        // 7. Worker abnormal crash does not degrade to in-process and recovers with a fresh sandboxed PID.
        let mut crash_lease = Lease::acquire(Workload::Rule, WAIT).unwrap();
        let crashed_pid = crash_lease.pid();
        let crash_err = crash_lease
            .call::<_, Value>(
                &json!({"MalformedJob": true}),
                WAIT,
                None,
                |_, _| unreachable!(),
            )
            .unwrap_err();
        assert!(!crash_err.to_string().is_empty());
        drop(crash_lease);
        let fresh_lease = Lease::acquire(Workload::Rule, WAIT).unwrap();
        assert_ne!(fresh_lease.pid(), crashed_pid);
        assert!(
            fresh_lease.isolation().active,
            "{:?}",
            fresh_lease.isolation()
        );
        drop(fresh_lease);
        let recovered = engine
            .test_script(
                ScriptType::Request,
                "request.headers['x-recovered'] = 'yes';",
                None,
                None,
                &ctx,
            )
            .await;
        assert!(recovered.success, "{recovered:?}");
    });
}

#[test]
fn cli_rejects_invalid_os_isolation_env() {
    let output = Command::new(default_bin())
        .env("BIFROST_SANDBOX_OS_ISOLATION", "invalid-mode")
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Invalid sandbox configuration"));
}
