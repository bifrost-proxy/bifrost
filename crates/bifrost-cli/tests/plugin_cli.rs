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
        c.env("BIFROST_DATA_DIR", temp.path())
            .env("BIFROST_DISABLE_TRAY", "1")
            .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
            .env("BIFROST_PLUGIN_PORT", &port)
            .env("BIFROST_PLUGIN_AGENT_TOKEN", "a".repeat(64))
            .args(["-p", &port]);
        c
    };
    let command = |args: &[&str]| {
        let output = cli()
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
    assert!(String::from_utf8_lossy(&denied.stderr).contains("local owner terminal required"));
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
            let spawn = headers.starts_with("POST /_bifrost/api/im-gateway/manager/tasks/spawn ");
            assert!(spawn || headers.starts_with("POST /_bifrost/api/plugins "));
            let lower = headers.to_lowercase();
            assert!(lower.contains(&format!("x-bifrost-plugin: {}", "a".repeat(64))));
            let len = lower
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            if spawn {
                assert_eq!(body["providerId"], "managed");
                assert_eq!(body["parentSessionKey"], "managed:me");
                assert!(!body.to_string().contains(&"a".repeat(64)));
            }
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
    assert!(spawn.status.success());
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
