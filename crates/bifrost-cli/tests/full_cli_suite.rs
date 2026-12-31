use std::process::Command;

use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn run_bifrost(data_dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_bifrost"))
        .args(args)
        .env("BIFROST_DATA_DIR", data_dir)
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env_remove("all_proxy")
        .output()
        .expect("run bifrost binary")
}

fn assert_ok_json(out: &std::process::Output, label: &str) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{label} failed (status={}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("{label} did not emit valid JSON: {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_cli_suite_binary_dispatches_all_agent_commands_and_device_routing() {
    let server = MockServer::start().await;
    let port = server.address().port();
    let port_str = port.to_string();
    let device_url = server.uri();

    // Breakpoint
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/breakpoint/settings"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"enabled": true, "max_body_bytes": 1048576})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/breakpoint/pending"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;

    // Replay
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/replay/stats"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"groups": 1, "requests": 2, "history": 3})),
        )
        .mount(&server)
        .await;

    // Workers
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/workers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"workers": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/workers/modes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"modes": []})))
        .mount(&server)
        .await;

    // Notify
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/notifications"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": [], "total": 0})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/notifications/unread-count"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"count": 0})))
        .mount(&server)
        .await;

    // Diagnostics
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/diagnostics/process-resolver"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/diagnostics/workers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&server)
        .await;

    // CA trust-probe & mobile-devices
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/trust-probe/sessions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"sessions": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/mobile-devices"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"devices": []})))
        .mount(&server)
        .await;

    // Agent skills, IM providers, Agent manager, Group, Port
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/agent/skills"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"skills": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/providers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"providers": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/manager/tasks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"agents": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/group"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0, "message": "ok", "data": {"list": [{"id": "g1", "name": "Core", "what": "desc", "visibility": 1, "create_time": "2026-01-01"}], "total": 1}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/ports"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;

    // DevTools status
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/devtools/status"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"enabled": true, "connected_pages": 0})),
        )
        .mount(&server)
        .await;

    // Traffic frames
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/traffic/tr-1/frames"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "frames": [{"frame_id": 1, "direction": "send", "frame_type": "text", "payload_preview": "ping"}],
            "has_more": false,
            "last_frame_id": 1
        })))
        .mount(&server)
        .await;

    // Rules API
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/rules"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"name": "demo", "enabled": true, "rule_count": 1}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/rules/demo"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "demo",
            "enabled": true,
            "content": "api.demo.test host://127.0.0.1:8080"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/rules/active-summary"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total": 1,
            "rules": [{"name": "demo", "rule_count": 1, "group_id": null, "group_name": null}],
            "variable_conflicts": [],
            "merged_content": "api.demo.test host://127.0.0.1:8080"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/_bifrost/api/rules/validate"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"valid": true, "rule_count": 1, "errors": [], "warnings": []}),
            ),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/rules/share-env/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"active": false})))
        .mount(&server)
        .await;

    // Values API
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/values"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "values": [{"name": "v1", "value": "hello"}],
            "total": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/values/v1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"name": "v1", "value": "hello"})),
        )
        .mount(&server)
        .await;

    // Scripts API
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/scripts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "request": [{"name": "s1"}],
            "response": [],
            "decode": [],
            "parser": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/scripts/request/local-s"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"name": "local-s", "content": "request.headers['a']='b';"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/scripts/request/s1"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"name": "s1", "content": "request.headers['x']='1';"})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/_bifrost/api/scripts/test"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"success": true, "duration_ms": 1, "logs": []})),
        )
        .mount(&server)
        .await;

    // Metrics / Sync / Whitelist API
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/system/overview"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"server": {"port": port}})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/metrics"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "memory_used": 1000, "memory_total": 2000, "cpu_usage": 1.0,
            "total_requests": 5, "active_connections": 0,
            "bytes_sent": 10, "bytes_received": 20, "bytes_sent_rate": 0.0,
            "bytes_received_rate": 0.0, "qps": 0.0, "max_qps": 0.0,
            "max_bytes_sent_rate": 0.0, "max_bytes_received_rate": 0.0,
            "http_requests": 5, "https_requests": 0, "tunnel_requests": 0,
            "ws_requests": 0, "wss_requests": 0, "h3_requests": 0,
            "h3s_requests": 0, "socks5_requests": 0, "timestamp": 1
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/metrics/apps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/metrics/hosts"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/metrics/history"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/sync/status"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "enabled": false, "auto_sync": false, "authorized": false,
            "has_session": false, "reachable": false, "remote_base_url": "",
            "syncing": false, "reason": "disabled"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/whitelist"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "mode": "local_only", "allow_lan": false, "whitelist": [], "temporary_whitelist": []
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/whitelist/pending"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;

    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path();

    // 1. New tool subcommands via -p <port> and --device <url>
    let bp = assert_ok_json(
        &run_bifrost(
            data_dir,
            &["-p", &port_str, "breakpoint", "status", "--json"],
        ),
        "breakpoint status",
    );
    assert_eq!(bp["ok"], true);

    let rp = assert_ok_json(
        &run_bifrost(
            data_dir,
            &["replay", "stats", "--device", &device_url, "--json"],
        ),
        "replay stats --device",
    );
    assert_eq!(rp["ok"], true);

    let wk = assert_ok_json(
        &run_bifrost(
            data_dir,
            &["workers", "list", "--device", &device_url, "--json"],
        ),
        "workers list --device",
    );
    assert_eq!(wk["ok"], true);

    let nt = assert_ok_json(
        &run_bifrost(
            data_dir,
            &["notify", "list", "--device", &device_url, "--json"],
        ),
        "notify list --device",
    );
    assert_eq!(nt["ok"], true);

    let dg = assert_ok_json(
        &run_bifrost(
            data_dir,
            &["diagnostics", "all", "--device", &device_url, "--json"],
        ),
        "diagnostics all --device",
    );
    assert_eq!(dg["ok"], true);

    let dt = assert_ok_json(
        &run_bifrost(
            data_dir,
            &[
                "devtools",
                "status",
                "--device",
                &device_url,
                "--format",
                "json",
            ],
        ),
        "devtools status --device",
    );
    assert_eq!(dt["ok"], true);

    let fr = assert_ok_json(
        &run_bifrost(
            data_dir,
            &["-p", &port_str, "traffic", "frames", "tr-1", "--json"],
        ),
        "traffic frames",
    );
    assert_eq!(fr["ok"], true);

    // 2. CA & Agent Skills via -p <port>
    assert_eq!(
        assert_ok_json(
            &run_bifrost(
                data_dir,
                &["-p", &port_str, "ca", "trust-probe", "list", "--json"]
            ),
            "ca trust-probe list",
        )["ok"],
        true
    );
    assert_eq!(
        assert_ok_json(
            &run_bifrost(
                data_dir,
                &["-p", &port_str, "ca", "mobile-devices", "list", "--json"]
            ),
            "ca mobile-devices list",
        )["ok"],
        true
    );
    assert_eq!(
        assert_ok_json(
            &run_bifrost(
                data_dir,
                &["-p", &port_str, "agent", "skills", "list", "--json"]
            ),
            "agent skills list",
        )["ok"],
        true
    );

    // 3. Rule validate / test / share-env / active + local & remote --json
    assert_eq!(
        assert_ok_json(
            &run_bifrost(
                data_dir,
                &[
                    "-p",
                    &port_str,
                    "rule",
                    "validate",
                    "-c",
                    "api.demo.test host://127.0.0.1:8080",
                    "--json"
                ],
            ),
            "rule validate",
        )["ok"],
        true
    );
    assert_eq!(
        assert_ok_json(
            &run_bifrost(
                data_dir,
                &[
                    "-p",
                    &port_str,
                    "rule",
                    "test",
                    "https://api.demo.test/x",
                    "--json"
                ],
            ),
            "rule test",
        )["ok"],
        true
    );
    assert_eq!(
        assert_ok_json(
            &run_bifrost(
                data_dir,
                &["-p", &port_str, "rule", "share-env", "status", "--json"]
            ),
            "rule share-env status",
        )["ok"],
        true
    );
    assert_ok_json(
        &run_bifrost(data_dir, &["-p", &port_str, "rule", "active", "--json"]),
        "rule active --json",
    );

    // Local rule / value / script / whitelist --json
    run_bifrost(
        data_dir,
        &["rule", "add", "local-r", "-c", "a.test status://200"],
    );
    assert_ok_json(
        &run_bifrost(data_dir, &["rule", "list", "--json"]),
        "rule list local --json",
    );
    assert_ok_json(
        &run_bifrost(data_dir, &["rule", "show", "local-r", "--json"]),
        "rule show local --json",
    );

    run_bifrost(data_dir, &["value", "add", "local-v", "abc"]);
    assert_ok_json(
        &run_bifrost(data_dir, &["value", "list", "--json"]),
        "value list local --json",
    );
    assert_ok_json(
        &run_bifrost(data_dir, &["value", "show", "local-v", "--json"]),
        "value show local --json",
    );

    run_bifrost(
        data_dir,
        &[
            "script",
            "add",
            "request",
            "local-s",
            "-c",
            "request.headers['a']='b';",
        ],
    );
    assert_ok_json(
        &run_bifrost(data_dir, &["script", "list", "--json"]),
        "script list local --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["script", "show", "request", "local-s", "--json"],
        ),
        "script show local --json",
    );
    assert_ok_json(
        &run_bifrost(data_dir, &["script", "run", "request", "local-s", "--json"]),
        "script run local --json",
    );
    let mock_file = tmp.path().join("mock.json");
    std::fs::write(
        &mock_file,
        r#"{"mock_request":{"url":"https://a.test","method":"GET","headers":{}}}"#,
    )
    .unwrap();
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &[
                "-p",
                &port_str,
                "script",
                "run",
                "request",
                "s1",
                "--input-file",
                mock_file.to_str().unwrap(),
                "--json",
            ],
        ),
        "script run --input-file --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &[
                "-p",
                &port_str,
                "script",
                "run",
                "local-s",
                "--input-file",
                mock_file.to_str().unwrap(),
                "--json",
            ],
        ),
        "script run fuzzy --input-file --json",
    );

    assert_ok_json(
        &run_bifrost(data_dir, &["whitelist", "list", "--json"]),
        "whitelist list local --json",
    );
    assert_ok_json(
        &run_bifrost(data_dir, &["whitelist", "status", "--json"]),
        "whitelist status local --json",
    );

    // 4. Remote --device <url> for rule / value / script / whitelist / metrics / sync --json
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "rule", "list", "--json"],
        ),
        "remote rule list --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "rule", "show", "demo", "--json"],
        ),
        "remote rule show --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "value", "list", "--json"],
        ),
        "remote value list --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "value", "show", "v1", "--json"],
        ),
        "remote value show --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "script", "list", "--json"],
        ),
        "remote script list --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &[
                "--device",
                &device_url,
                "script",
                "list",
                "--type",
                "request",
                "--json",
            ],
        ),
        "remote script list filtered --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &[
                "--device",
                &device_url,
                "script",
                "show",
                "request",
                "s1",
                "--json",
            ],
        ),
        "remote script show --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "whitelist", "pending", "--json"],
        ),
        "remote whitelist pending --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "metrics", "summary", "--json"],
        ),
        "remote metrics summary --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "metrics", "apps", "--json"],
        ),
        "remote metrics apps --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "metrics", "hosts", "--json"],
        ),
        "remote metrics hosts --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &[
                "--device",
                &device_url,
                "metrics",
                "history",
                "--limit",
                "5",
                "--json",
            ],
        ),
        "remote metrics history --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "sync", "status", "--json"],
        ),
        "remote sync status --json",
    );

    // 5. Invalid --device exits non-zero cleanly
    let bad_dev = run_bifrost(
        data_dir,
        &["--device", "nonexistent-device-xyz", "breakpoint", "status"],
    );
    assert!(!bad_dev.status.success());

    // 6. Remote script run without explicit type exits non-zero cleanly
    let missing_type = run_bifrost(
        data_dir,
        &["--device", &device_url, "script", "run", "s1", "--json"],
    );
    assert!(!missing_type.status.success());

    // 7. Phase 2: im & agent remote routing via --device, long-tail --json, and fail-closed guards
    let im_out = run_bifrost(
        data_dir,
        &["--device", &device_url, "im", "provider", "list", "--json"],
    );
    assert!(
        im_out.status.success(),
        "im provider list --device failed: {}",
        String::from_utf8_lossy(&im_out.stderr)
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "agent", "list", "--json"],
        ),
        "remote agent list --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "group", "list", "--json"],
        ),
        "remote group list --json",
    );
    assert_ok_json(
        &run_bifrost(
            data_dir,
            &["--device", &device_url, "port", "list", "--json"],
        ),
        "remote port list --json",
    );
    let gen_ca = run_bifrost(data_dir, &["ca", "generate"]);
    assert!(gen_ca.status.success(), "ca generate failed");
    let ca_info = assert_ok_json(
        &run_bifrost(data_dir, &["ca", "info", "--json"]),
        "local ca info --json",
    );
    assert_eq!(ca_info["ok"], true);
    assert_eq!(ca_info["certificate"]["is_ca"], true);

    // Local-only lifecycle commands with non-local --device must fail closed before dispatch
    let bad_stop = run_bifrost(data_dir, &["--device", &device_url, "stop"]);
    assert!(!bad_stop.status.success());
    let bad_stop_err = String::from_utf8_lossy(&bad_stop.stderr);
    assert!(
        bad_stop_err.contains("not supported in Client mode"),
        "expected fail-closed client rejection, got: {bad_stop_err}"
    );

    // Internal worker under agent must remain local-only
    let bad_worker = run_bifrost(
        data_dir,
        &["--device", &device_url, "agent", "external-runner-worker"],
    );
    assert!(!bad_worker.status.success());

    // Unsaved non-loopback plain HTTP --device URL must fail closed
    let bad_http = run_bifrost(
        data_dir,
        &[
            "--device",
            "http://198.51.100.10:9900",
            "breakpoint",
            "status",
        ],
    );
    assert!(!bad_http.status.success());
    let bad_http_err = String::from_utf8_lossy(&bad_http.stderr);
    assert!(
        bad_http_err.contains("plain HTTP") || bad_http_err.contains("HTTPS"),
        "expected plain-HTTP rejection, got: {bad_http_err}"
    );
}
