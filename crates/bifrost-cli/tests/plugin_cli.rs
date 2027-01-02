//! The real CLI and stdio parser with a loopback contract fixture. The full
//! SQLite round trip lives in e2e-tests/tests/test_plugin_center.sh.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

#[test]
fn plugin_cli_and_agent_stdio_send_only_the_authorized_contract() {
    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let cli = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_bifrost"));
        c.env_clear()
            .env("HOME", temp.path())
            .env("BIFROST_DATA_DIR", temp.path())
            .env("BIFROST_DISABLE_TRAY", "1")
            .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
            .env("BIFROST_PLUGIN_PORT", &port)
            .env("BIFROST_PLUGIN_AGENT_TOKEN", "a".repeat(64));
        c
    };
    let command = |args: &[&str]| {
        let mut process = cli();
        if !matches!(args[0], "help" | "list" | "describe" | "run") {
            process
                .env_remove("BIFROST_PLUGIN_AGENT_TOKEN")
                .env("BIFROST_PLUGIN_TOKEN", "b".repeat(64))
                .args(["-p", &port]);
        }
        let output = process
            .arg("plugin")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(output.status.success(), "plugin {}", args[0]);
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let help = command(&["help"]);
    assert_eq!(help["name"], "plugin");
    assert!(help["commands"].as_array().unwrap().iter().any(|c| {
        c["name"] == "describe" && c["description"].as_str().unwrap().contains("record_access")
    }));
    assert!(help["commands"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "install" && c["usage"].as_str().unwrap().contains("DIRECTORY")));
    // Only a local terminal may bootstrap. An agent lease must never be
    // accepted, even when the data directory has not been initialized yet.
    let denied = cli().args(["plugin", "init"]).output().unwrap();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr)
        .contains("credential.manage: operation not authorized"));
    let init = cli()
        .env_remove("BIFROST_PLUGIN_AGENT_TOKEN")
        .env_remove("BIFROST_MANAGER_TASK_ID")
        .env_remove("BIFROST_MANAGER_SESSION")
        .env_remove("BIFROST_EXTERNAL_CLI_WORKER")
        .args(["plugin", "init", "--json"])
        .output()
        .unwrap();
    assert!(init.status.success());
    let init: Value = serde_json::from_slice(&init.stdout).unwrap();
    assert_eq!(init["token"].as_str().unwrap().len(), 64);
    let missing = cli()
        .args(["plugin", "install"])
        .arg(temp.path())
        .output()
        .unwrap();
    assert!(!missing.status.success());
    let fixture = std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            loop {
                let n = reader.read_line(&mut headers).unwrap();
                if n <= 2 {
                    break;
                }
            }
            assert!(headers.starts_with("POST /_bifrost/api/plugins "));
            let lower = headers.to_lowercase();

            let len = lower
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            if matches!(body["op"].as_str(), Some("list" | "describe" | "run")) {
                assert!(lower.contains("x-bifrost-delegated: agent"));
                assert!(lower.contains(&format!("x-bifrost-plugin: {}", "a".repeat(64))));
            } else {
                assert!(!lower.contains("x-bifrost-delegated:"));
                assert!(lower.contains(&format!("x-bifrost-plugin: {}", "b".repeat(64))));
            }
            assert!(!body.to_string().contains(&"a".repeat(64)));
            let response = body.to_string();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
            if body["op"] == "audit" {
                break;
            }
        }
    });
    let spawn = cli()
        .env("BIFROST_MANAGER_SESSION", "managed:me")
        .env("BIFROST_MANAGER_PROVIDER", "managed")
        .args(["agent", "spawn", "Read palette", "--json"])
        .output()
        .unwrap();
    assert!(!spawn.status.success());
    assert!(String::from_utf8_lossy(&spawn.stderr).contains("remote.exec"));
    let package = command(&[
        "install",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/plugins/studio"),
    ]);
    assert_eq!(package["package"]["manifest"]["id"], "studio");
    assert!(package["package"]["react"]
        .as_str()
        .unwrap()
        .contains("Bifrost.mount"));
    assert_eq!(
        command(&["create", "studio", "a", "--space", "lab"])["space"],
        "lab"
    );
    assert_eq!(
        command(&[
            "mount",
            "a",
            "--provider",
            "p",
            "--member",
            "m",
            "--permissions",
            "browse,paint"
        ])["permissions"],
        json!(["browse", "paint"])
    );
    assert_eq!(
        command(&[
            "run",
            "a",
            "paint",
            "--input",
            "{\"name\":\"iris\"}",
            "--key",
            "once",
            "--revision",
            "42"
        ])["revision"],
        42
    );
    for op in ["enable", "disable", "uninstall", "unmount", "describe"] {
        assert_eq!(command(&[op, "a"])["op"], op);
    }
    assert_eq!(command(&["list"])["op"], "list");
    assert_eq!(
        command(&["records", "a"]),
        json!({"op":"records","instance":"a"})
    );
    assert_eq!(
        command(&["events", "subscribe", "a", "swatch.added", "onSwatch"]),
        json!({"op":"events","command":"subscribe","instance":"a","topic":"swatch.added","action":"onSwatch"})
    );
    assert_eq!(
        command(&["jobs", "approve", "a", "j", "--confirm", "review"]),
        json!({"op":"jobs","command":"approve","instance":"a","job":"j","confirm":"review"})
    );
    assert_eq!(
        command(&["jobs", "preview", "a", "digest"]),
        json!({"op":"jobs","command":"preview","instance":"a","capability":"digest"})
    );
    assert_eq!(
        command(&[
            "jobs",
            "grant",
            "a",
            "digest",
            "--delegate-seconds",
            "600",
            "--confirm",
            "review"
        ]),
        json!({"op":"jobs","command":"grant","instance":"a","capability":"digest","confirm":"review","delegate_seconds":600})
    );
    assert_eq!(
        command(&["jobs", "undelegate", "a", "j"]),
        json!({"op":"jobs","command":"undelegate","instance":"a","job":"j"})
    );
    let mut child = cli()
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for (id, op) in ["describe", "install"].iter().enumerate() {
        writeln!(stdin,"{}",json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"plugin","arguments":{"op":op,"instance":"a"}}})).unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let replies: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(replies.len(), 2);
    assert!(replies
        .iter()
        .all(|r| r["result"]["isError"] == (r["id"] == 1)));
    assert_eq!(command(&["audit"])["op"], "audit");
    fixture.join().unwrap();
}

fn isolated(temp: &tempfile::TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bifrost"));
    cmd.env_clear()
        .current_dir(temp.path())
        .env("HOME", temp.path())
        .env("TMPDIR", temp.path())
        .env("BIFROST_DATA_DIR", temp.path())
        .env("BIFROST_DISABLE_TRAY", "1")
        .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1");
    #[cfg(windows)]
    {
        cmd.env("USERPROFILE", temp.path())
            .env("TEMP", temp.path())
            .env("TMP", temp.path());
        // Winsock requires SystemRoot/SystemDrive on Windows; without it
        // loopback TCP connections fail with WSAEPROVIDERFAILEDINIT (10106).
        for key in ["SystemRoot", "SystemDrive", "WINDIR"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
    }
    // In instrumented CI, keep compiler output in the harness directory.
    // The isolated working directory must remain empty on denied operations.
    if let Some(file) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env(
            "LLVM_PROFILE_FILE",
            std::env::current_dir().unwrap().join(file),
        );
    }
    cmd
}

#[test]
fn delegated_commands_stop_before_logging_or_target_access() {
    let temp = tempfile::tempdir().unwrap();
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = trap.local_addr().unwrap().port().to_string();
    let run = |args: &[&str]| {
        isolated(&temp)
            .env("BIFROST_DELEGATED", "1")
            .env("BIFROST_OWNER", "true")
            .env("BIFROST_PLUGIN_TOKEN", "a".repeat(64))
            .env("BIFROST_PLUGIN_PORT", &port)
            .env("BIFROST_FORCE_UPDATE_CHECK", "1")
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["--version"][..],
        &["--help"],
        &["plugin", "dev", "components", "Table"],
        &["im", "provider", "--help"],
    ] {
        assert!(run(args).status.success(), "{args:?}");
    }
    for args in [
        &[][..],
        &["st"],
        &["sp", "status"],
        &["update", "--yes"],
        &["im", "owner-grants", "clear"],
        &["traffic", "clear", "--yes"],
        &["traffic", "get", "1", "--request-body"],
        &["search", "SECRET_VALUE"],
        &["client", "target", "list"],
        &["client", "traffic", "clear", "--yes"],
        &["agent", "external-runner-worker"],
        &["agent", "report", "SECRET_VALUE", "--task", "a"],
        &["agent", "stop", "a"],
        &["plugin", "list"],
        &["plugin", "install", "SECRET_VALUE"],
        &["plugin", "dev", "new", "hidden", "--id", "fake"],
        &["--device", "other", "plugin", "help"],
        &["--log-dir", "hidden", "plugin", "help"],
        &["remote", "mcp", "--device", "other"],
        &["mcp", "--endpoint", "SECRET_VALUE"],
        &["__tray"],
        &["__sandbox-worker", "script"],
        &["__sandbox-worker", "repl"],
        &["__automation-host"],
        &["__cua-helper"],
        &["__bifrost_proxy_snapshot"],
        &["__bifrost_restore_dormant_proxy"],
        &["unregistered", "SECRET_VALUE"],
    ] {
        let out = run(args);
        assert!(!out.status.success(), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(!String::from_utf8_lossy(&out.stderr).contains("SECRET_VALUE"));
    }
    for key in [
        "BIFROST_MANAGER_PROVIDER",
        "BIFROST_EXTERNAL_CLI_WORKER",
        "BIFROST_WORKER_RELAY",
        "BIFROST_IM_GATEWAY_WORKER",
        "BIFROST_PARENT_SESSION",
        "BIFROST_PLUGIN_AGENT_TOKEN",
    ] {
        let out = isolated(&temp)
            .env(key, "1")
            .env("BIFROST_PLUGIN_TOKEN", "a".repeat(64))
            .env("BIFROST_PLUGIN_PORT", &port)
            .args(["plugin", "list"])
            .output()
            .unwrap();
        assert!(!out.status.success(), "{key}");
    }
    for args in [
        &["-p", &port, "plugin", "list"][..],
        &["--host", "127.0.0.1", "plugin", "list"],
        &["plugin", "list"],
        &["plugin", "audit"],
        &["agent", "spawn", "SECRET_VALUE"],
    ] {
        let out = isolated(&temp)
            .env("BIFROST_PLUGIN_AGENT_TOKEN", "a".repeat(64))
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?}");
    }
    trap.set_nonblocking(true).unwrap();
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
}

fn mcp_session(mut cmd: Command, calls: Vec<Value>) -> Vec<Value> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{}", json!({"id":0,"method":"tools/list"})).unwrap();
    let count = calls.len();
    for (i, params) in calls.into_iter().enumerate() {
        writeln!(
            stdin,
            "{}",
            json!({"id":i+1,"method":"tools/call","params":params})
        )
        .unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let mut result = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    result.sort_by_key(|r| r["id"].as_u64().unwrap());
    assert_eq!(result.len(), count + 1);
    result
}

#[test]
fn ordinary_stdio_never_inherits_admin_or_creates_an_executor() {
    let temp = tempfile::tempdir().unwrap();
    for args in [
        &["mcp", "--mode", "full"][..],
        &["remote", "mcp", "--local"],
    ] {
        let mut cmd = isolated(&temp);
        cmd.env("BIFROST_MANAGER_SESSION", "owner")
            .env("BIFROST_PLUGIN_TOKEN", "a".repeat(64))
            .env("BIFROST_OWNER", "true")
            .args(args);
        let mut calls = vec![
            json!({"name":"plugin","arguments":{"op":"components","name":"Table"}}),
            json!({"name":"plugin","arguments":{"op":"list"}}),
            json!({"name":"plugin","arguments":{"op":"components","device":""}}),
            json!({"name":"plugin","arguments":{"op":"run","role":"owner"}}),
        ];
        for name in [
            "browser_batch",
            "computer_batch",
            "automation_repl",
            "remote_file",
            "remote_exec",
            "remote_job",
            "list_devices",
            "browser_fake",
            "browser_status",
            "computer_status",
        ] {
            calls.push(json!({"name":name,"arguments":{"target":"other","role":"owner","steps":[{"command":"fake"}]}}));
        }
        let replies = mcp_session(cmd, calls);
        let tools = &replies[0]["result"]["tools"];
        assert_eq!(tools.as_array().unwrap().len(), 1);
        assert_eq!(
            tools[0]["inputSchema"]["properties"]["op"]["enum"],
            json!(["components"])
        );
        assert_eq!(replies[1]["result"]["isError"], false);
        assert!(replies[2..].iter().all(|r| r["result"]["isError"] == true));
    }
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
}

#[test]
fn member_stdio_rechecks_every_call_and_never_offloads_plugin_data() {
    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let fixture = std::thread::spawn(move || {
        for (status, body) in [
            (
                "200 OK",
                r#"{"mime_type":"application/pdf","data_base64":"YWJj"}"#,
            ),
            ("403 Forbidden", "SECRET_VALUE"),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&socket);
            let mut headers = String::new();
            while reader.read_line(&mut headers).unwrap() > 2 {}
            let headers = headers.to_ascii_lowercase();
            assert!(headers.starts_with("post /_bifrost/api/plugins "));
            assert!(headers.contains("x-bifrost-delegated: member"));
            assert!(headers.contains(&format!("x-bifrost-plugin: {}", "b".repeat(64))));
            let len = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"op":"list"})
            );
            write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let mut cmd = isolated(&temp);
    cmd.env("BIFROST_PLUGIN_TOKEN", "b".repeat(64))
        .env("BIFROST_PLUGIN_PORT", port)
        .arg("mcp");
    let list = json!({"name":"plugin","arguments":{"op":"list"}});
    let replies = mcp_session(
        cmd,
        vec![
            json!({"name":"plugin","arguments":{"op":"list","output":"out.pdf"}}),
            json!({"name":"plugin","arguments":{"op":"list","device":""}}),
            json!({"name":"plugin","arguments":{"op":"list","target":null}}),
            json!({"name":"plugin","arguments":{"op":"list","owner":true}}),
            json!({"name":"plugin","arguments":{"op":"install"}}),
            list.clone(),
            list,
        ],
    );
    assert!(replies[1..6].iter().all(|r| r["result"]["isError"] == true));
    let successes = replies[6..]
        .iter()
        .filter(|r| r["result"]["isError"] == false)
        .collect::<Vec<_>>();
    assert_eq!(successes.len(), 1);
    assert!(successes[0]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("data_base64"));
    assert!(!json!(replies).to_string().contains("SECRET_VALUE"));
    assert_eq!(temp.path().read_dir().unwrap().count(), 0);
    fixture.join().unwrap();
}

#[test]
fn worker_mailbox_is_bound_to_loopback_and_cannot_authorize_other_commands() {
    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let capability = uuid::Uuid::new_v4().to_string();
    let worker = || {
        let mut cli = isolated(&temp);
        cli.env("BIFROST_MAILBOX_CAPABILITY", &capability)
            .env("BIFROST_MANAGER_TASK_ID", "synthetic")
            .args(["--host", "127.0.0.1", "--port", &port]);
        cli
    };
    let report = ["agent", "report", "synthetic", "--silent", "--json"];
    for out in [
        worker()
            .args(["traffic", "clear", "--yes"])
            .output()
            .unwrap(),
        worker()
            .env(
                "BIFROST_INTERNAL_CLIENT_BASE_URL",
                format!("http://127.0.0.1:{port}"),
            )
            .args(report)
            .output()
            .unwrap(),
        worker()
            .env("BIFROST_MAILBOX_CAPABILITY", "malformed")
            .args(report)
            .output()
            .unwrap(),
        worker()
            .args(["agent", "mailbox", "read", ".."])
            .output()
            .unwrap(),
    ] {
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stderr).contains(&capability));
    }
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    listener.set_nonblocking(false).unwrap();
    let mut child = worker()
        .args(report)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    listener.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut conn = loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                break stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if let Some(status) = child.try_wait().unwrap() {
                    let out = child.wait_with_output().unwrap();
                    panic!(
                        "worker exited before connecting ({status}): {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for worker mailbox connection"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => panic!("listener accept failed: {e}"),
        }
    };
    let mut reader = BufReader::new(&conn);
    let mut headers = String::new();
    while reader.read_line(&mut headers).unwrap() > 2 {}
    let headers = headers.to_ascii_lowercase();
    assert!(headers.starts_with("post /_bifrost/api/im-gateway/manager/mailbox/send "));
    assert!(headers.contains("x-bifrost-delegated: mailbox"));
    assert!(headers.contains(&format!("x-bifrost-mailbox-capability: {capability}")));
    assert!(!headers.contains("x-bifrost-plugin"));
    let len = headers
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["fromTaskId"],
        "synthetic"
    );
    write!(
        conn,
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
    )
    .unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
}
