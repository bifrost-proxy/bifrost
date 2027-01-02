use super::query::*;
use super::*;
use base64::Engine;
use bifrost_command::{
    FilterCondition, SearchArgs, TrafficGetArgs, TrafficListArgs, TrafficListDirection,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn new_executor() -> RemoteInvokeExecutor {
    RemoteInvokeExecutor::new("127.0.0.1", 8800)
}

// --- validate_search_args -------------------------------------------------

#[test]
fn validate_search_args_rejects_too_long_keyword() {
    let executor = new_executor();
    let args = SearchArgs {
        keyword: "a".repeat(MAX_QUERY_LEN + 1),
        ..Default::default()
    };
    let err = executor.validate_search_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("query param too long"), "msg={msg}");
}

#[test]
fn validate_search_args_rejects_control_characters() {
    let executor = new_executor();
    let args = SearchArgs {
        keyword: format!("ok{}bad", '\u{0007}'),
        ..Default::default()
    };
    let err = executor.validate_search_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("must not contain ASCII control characters"),
        "msg={msg}"
    );
}

#[test]
fn validate_search_args_rejects_invalid_domain() {
    let executor = new_executor();
    let mut args = SearchArgs {
        keyword: "ok".to_string(),
        ..Default::default()
    };
    args.filters.domains.push("bad host".to_string());
    let err = executor.validate_search_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("domain param contains invalid characters"),
        "msg={msg}"
    );
}

#[test]
fn validate_search_args_rejects_invalid_content_type_filter() {
    let executor = new_executor();
    let mut args = SearchArgs {
        keyword: "ok".to_string(),
        ..Default::default()
    };
    args.filters
        .content_types
        .push("application/json@".to_string());
    let err = executor.validate_search_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("content_type param contains invalid characters"),
        "msg={msg}"
    );
}

#[test]
fn validate_search_args_rejects_unsupported_protocol_filter() {
    let executor = new_executor();
    let mut args = SearchArgs {
        keyword: "ok".to_string(),
        ..Default::default()
    };
    args.filters.protocols.push("ftp".to_string());
    let err = executor.validate_search_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("unsupported protocol filter 'ftp'"),
        "msg={msg}"
    );
}

#[test]
fn validate_search_args_rejects_unsupported_status_filter() {
    let executor = new_executor();
    let mut args = SearchArgs {
        keyword: "ok".to_string(),
        ..Default::default()
    };
    args.filters.status_ranges.push("1xx".to_string());
    let err = executor.validate_search_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unsupported status filter '1xx'"), "msg={msg}");
}

#[test]
fn validate_search_args_rejects_unsupported_method_condition() {
    let executor = new_executor();
    let mut args = SearchArgs {
        keyword: "ok".to_string(),
        ..Default::default()
    };
    args.filters.conditions.push(FilterCondition {
        field: "method".to_string(),
        operator: "eq".to_string(),
        value: "INVALID".to_string(),
    });
    let err = executor.validate_search_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("unsupported method filter 'INVALID'"),
        "msg={msg}"
    );
}

#[test]
fn validate_search_args_accepts_valid_filters() {
    let executor = new_executor();
    let mut args = SearchArgs {
        keyword: "nextoncall".to_string(),
        ..Default::default()
    };
    args.filters.protocols = vec!["http".to_string(), "https".to_string()];
    args.filters.status_ranges = vec!["2xx".to_string(), "error".to_string()];
    args.filters.content_types = vec!["application/json".to_string()];
    args.filters.conditions = vec![
        FilterCondition {
            field: "method".to_string(),
            operator: "eq".to_string(),
            value: "GET".to_string(),
        },
        FilterCondition {
            field: "host".to_string(),
            operator: "eq".to_string(),
            value: "example.com".to_string(),
        },
        FilterCondition {
            field: "path".to_string(),
            operator: "eq".to_string(),
            value: "/v1".to_string(),
        },
    ];
    executor
        .validate_search_args(&args)
        .expect("valid filters should pass");
}

// --- validate_traffic_list_args ------------------------------------------

#[test]
fn validate_traffic_list_args_accepts_valid_params() {
    let executor = new_executor();
    let args = TrafficListArgs {
        method: Some("POST".to_string()),
        protocol: Some("https".to_string()),
        host: Some("api.example.com".to_string()),
        url: Some("/v1/chat".to_string()),
        path: Some("/v1".to_string()),
        content_type: Some("application/json".to_string()),
        client_ip: Some("127.0.0.1".to_string()),
        client_app: Some("curl".to_string()),
        ..Default::default()
    };
    executor
        .validate_traffic_list_args(&args)
        .expect("valid traffic list args should pass");
}

#[test]
fn validate_traffic_list_args_rejects_invalid_method() {
    let executor = new_executor();
    let args = TrafficListArgs {
        method: Some("INVALID".to_string()),
        ..Default::default()
    };
    let err = executor.validate_traffic_list_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unsupported method 'INVALID'"), "msg={msg}");
}

#[test]
fn validate_traffic_list_args_rejects_invalid_protocol() {
    let executor = new_executor();
    let args = TrafficListArgs {
        protocol: Some("ftp".to_string()),
        ..Default::default()
    };
    let err = executor.validate_traffic_list_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unsupported protocol 'ftp'"), "msg={msg}");
}

#[test]
fn validate_traffic_list_args_rejects_invalid_client_ip_characters() {
    let executor = new_executor();
    let args = TrafficListArgs {
        client_ip: Some("10.0.0.1/24".to_string()),
        ..Default::default()
    };
    let err = executor.validate_traffic_list_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("client_ip param contains invalid characters"),
        "msg={msg}"
    );
}

// --- validate_traffic_get_args -------------------------------------------

#[test]
fn validate_traffic_get_args_accepts_valid_id() {
    let executor = new_executor();
    let args = TrafficGetArgs {
        id: "REQ-123abc".to_string(),
        request_body: false,
        response_body: false,
        ..Default::default()
    };
    executor
        .validate_traffic_get_args(&args)
        .expect("valid id should pass");
}

#[test]
fn validate_traffic_get_args_rejects_too_long_id() {
    let executor = new_executor();
    let args = TrafficGetArgs {
        id: "x".repeat(MAX_ID_LEN + 1),
        request_body: false,
        response_body: false,
        ..Default::default()
    };
    let err = executor.validate_traffic_get_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("id param too long"), "msg={msg}");
}

#[test]
fn validate_traffic_get_args_rejects_invalid_characters() {
    let executor = new_executor();
    let args = TrafficGetArgs {
        id: "bad id!".to_string(),
        request_body: false,
        response_body: false,
        ..Default::default()
    };
    let err = executor.validate_traffic_get_args(&args).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("must contain only alphanumeric characters and hyphens"),
        "msg={msg}"
    );
}

// --- parse_and_validate_args ---------------------------------------------

#[test]
fn parse_and_validate_args_skips_validation_for_shell_exec_kind() {
    let executor = new_executor();
    let cmd = RemoteCommand {
        kind: crate::types::CommandKind::ShellExec,
        args_json: Some("not-json".to_string()),
        ..Default::default()
    };
    let args = executor
        .parse_and_validate_args(&cmd)
        .expect("shell exec should bypass arg parsing");
    assert!(args.id.is_none());
    assert!(args.query.is_none());
    assert!(args.method.is_none());
    assert!(args.limit.is_none());
}

#[test]
fn parse_and_validate_args_rejects_invalid_direction() {
    let executor = new_executor();
    let cmd = RemoteCommand {
        command: "traffic.list".to_string(),
        args_json: Some("{\"direction\":\"sideways\"}".to_string()),
        ..Default::default()
    };
    let err = executor.parse_and_validate_args(&cmd).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("direction must be one of"), "msg={msg}");
}

#[test]
fn parse_and_validate_args_rejects_invalid_method() {
    let executor = new_executor();
    let cmd = RemoteCommand {
        command: "traffic.list".to_string(),
        args_json: Some("{\"method\":\"INVALID\"}".to_string()),
        ..Default::default()
    };
    let err = executor.parse_and_validate_args(&cmd).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("method must be one of"), "msg={msg}");
}

#[test]
fn parse_and_validate_args_rejects_invalid_protocol() {
    let executor = new_executor();
    let cmd = RemoteCommand {
        command: "traffic.list".to_string(),
        args_json: Some("{\"protocol\":\"ftp\"}".to_string()),
        ..Default::default()
    };
    let err = executor.parse_and_validate_args(&cmd).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("protocol must be one of"), "msg={msg}");
}

#[test]
fn parse_and_validate_args_rejects_status_out_of_range() {
    let executor = new_executor();
    let cmd = RemoteCommand {
        command: "traffic.list".to_string(),
        args_json: Some("{\"status\":99}".to_string()),
        ..Default::default()
    };
    let err = executor.parse_and_validate_args(&cmd).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("status must be between 100 and 599"),
        "msg={msg}"
    );
}

// --- command_args_from_* helpers -----------------------------------------

#[test]
fn command_args_from_traffic_list_maps_all_relevant_fields() {
    let executor = new_executor();
    let args = TrafficListArgs {
        limit: Some(10),
        cursor: Some(42),
        direction: TrafficListDirection::Forward,
        method: Some("GET".to_string()),
        status: Some(200),
        status_min: Some(200),
        status_max: Some(299),
        protocol: Some("https".to_string()),
        host: Some("api.example.com".to_string()),
        url: Some("/v1/chat".to_string()),
        path: Some("/v1".to_string()),
        content_type: Some("application/json".to_string()),
        client_ip: Some("127.0.0.1".to_string()),
        client_app: Some("cli".to_string()),
        has_rule_hit: Some(true),
        is_websocket: Some(true),
        is_sse: Some(false),
        is_tunnel: Some(true),
        ..TrafficListArgs::default()
    };
    let cmd_args = executor.command_args_from_traffic_list(&args);
    assert_eq!(cmd_args.limit, args.limit);
    assert_eq!(cmd_args.cursor, args.cursor);
    assert_eq!(cmd_args.direction.as_deref(), Some("forward"));
    assert_eq!(cmd_args.method, args.method);
    assert_eq!(cmd_args.status, args.status);
    assert_eq!(cmd_args.status_min, args.status_min);
    assert_eq!(cmd_args.status_max, args.status_max);
    assert_eq!(cmd_args.protocol, args.protocol);
    assert_eq!(cmd_args.host, args.host);
    assert_eq!(cmd_args.url, args.url);
    assert_eq!(cmd_args.path, args.path);
    assert_eq!(cmd_args.content_type, args.content_type);
    assert_eq!(cmd_args.client_ip, args.client_ip);
    assert_eq!(cmd_args.client_app, args.client_app);
    assert_eq!(cmd_args.has_rule_hit, args.has_rule_hit);
    assert_eq!(cmd_args.is_websocket, args.is_websocket);
    assert_eq!(cmd_args.is_sse, args.is_sse);
    assert_eq!(cmd_args.is_tunnel, args.is_tunnel);
}

#[test]
fn command_args_from_traffic_get_maps_id_and_body_flags() {
    let executor = new_executor();
    let args = TrafficGetArgs {
        id: "REQ-1".to_string(),
        request_body: true,
        response_body: false,
        ..Default::default()
    };
    let cmd_args = executor.command_args_from_traffic_get(&args);
    assert_eq!(cmd_args.id.as_deref(), Some("REQ-1"));
    assert_eq!(cmd_args.request_body, Some(true));
    assert_eq!(cmd_args.response_body, Some(false));
}

// --- validate_query & transport kind -------------------------------------

#[test]
fn validate_query_covers_all_variants() {
    let executor = new_executor();

    let search = CanonicalQueryCommand::Search(SearchArgs::default());
    executor
        .validate_query(&search)
        .expect("search args should be valid by default");

    let list = CanonicalQueryCommand::TrafficList(TrafficListArgs::default());
    executor
        .validate_query(&list)
        .expect("traffic list args should be valid by default");

    let get = CanonicalQueryCommand::TrafficGet(TrafficGetArgs {
        id: "REQ-1".to_string(),
        request_body: false,
        response_body: false,
        ..Default::default()
    });
    executor
        .validate_query(&get)
        .expect("traffic get args should be valid");

    let clear =
        CanonicalQueryCommand::TrafficClear(bifrost_command::TrafficClearArgs { ids: None });
    let err = executor.validate_query(&clear).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("traffic.clear is not enabled for remote invoke"),
        "msg={msg}"
    );
}

#[test]
fn validate_query_transport_kind_enforces_mutating_guard() {
    let executor = new_executor();
    let clear =
        CanonicalQueryCommand::TrafficClear(bifrost_command::TrafficClearArgs { ids: None });
    let err = executor
        .validate_query_transport_kind(crate::types::CommandKind::QueryReadonly, &clear)
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("mutating query 'traffic.clear' cannot be sent as query.readonly"),
        "msg={msg}"
    );

    let search = CanonicalQueryCommand::Search(SearchArgs::default());
    executor
        .validate_query_transport_kind(crate::types::CommandKind::QueryReadonly, &search)
        .expect("readonly search should be allowed");
}

// --- execute_power_op & file op wrappers ---------------------------------

#[tokio::test]
async fn execute_power_op_without_manager_uses_admin_fallback() {
    let executor = new_executor();
    let cmd = RemoteCommand {
        command: "status".to_string(),
        ..Default::default()
    };
    let err = executor.execute_power_op(&cmd).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("power.status request failed"), "msg={msg}");
}

async fn serve_single_http_response(
    expected_request_line: &'static str,
    response_body: &'static str,
) -> (u16, tokio::task::JoinHandle<()>) {
    serve_single_http_response_with_status(expected_request_line, "200 OK", response_body).await
}

async fn serve_single_http_response_with_status(
    expected_request_line: &'static str,
    response_status: &'static str,
    response_body: &'static str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake admin server");
    let port = listener.local_addr().expect("fake admin address").port();
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept fake admin request");
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let read = stream
                .read(&mut chunk)
                .await
                .expect("read fake admin request");
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
            assert!(
                request.len() <= 16 * 1024,
                "request headers unexpectedly large"
            );
        }
        let request = String::from_utf8_lossy(&request);
        let request_line = request.lines().next().unwrap_or_default();
        assert_eq!(request_line, expected_request_line);
        let response = format!(
            "HTTP/1.1 {response_status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        stream
            .write_all(response.as_bytes())
            .await
            .expect("write fake admin response");
    });
    (port, handle)
}

#[tokio::test]
async fn execute_power_op_status_uses_admin_fallback_when_isolated() {
    let (port, server) = serve_single_http_response(
        "GET /_bifrost/api/power/status HTTP/1.1",
        r#"{"mode":"auto","active":true}"#,
    )
    .await;
    let executor = RemoteInvokeExecutor::new("127.0.0.1", port);
    let command = RemoteCommand {
        command: "status".to_string(),
        ..Default::default()
    };

    let body = executor
        .execute_power_op(&command)
        .await
        .expect("power status through admin fallback");

    let value: serde_json::Value = serde_json::from_str(&body).expect("power JSON");
    assert_eq!(
        value.get("mode").and_then(|mode| mode.as_str()),
        Some("auto")
    );
    assert_eq!(
        value.get("active").and_then(|active| active.as_bool()),
        Some(true)
    );
    server.await.expect("fake admin server completes");
}

#[tokio::test]
async fn execute_power_admin_fallback_covers_mutations_validation_and_http_errors() {
    for (command_name, endpoint) in [("on", "on"), ("off", "off")] {
        let request_line =
            Box::leak(format!("POST /_bifrost/api/power/{endpoint} HTTP/1.1").into_boxed_str());
        let (port, server) = serve_single_http_response(request_line, r#"{"ok":true}"#).await;
        let executor = RemoteInvokeExecutor::new("127.0.0.1", port);
        let command = RemoteCommand {
            command: command_name.to_string(),
            ..Default::default()
        };
        assert!(executor.execute_power_op_via_admin(&command).await.is_ok());
        server.await.unwrap();
    }

    let (port, server) = serve_single_http_response(
        "POST /_bifrost/api/power/mode HTTP/1.1",
        r#"{"mode":"always"}"#,
    )
    .await;
    let executor = RemoteInvokeExecutor::new("127.0.0.1", port);
    let set_mode = RemoteCommand {
        command: "set_mode".to_string(),
        args_json: Some(r#"{"mode":"always"}"#.to_string()),
        ..Default::default()
    };
    assert!(executor
        .execute_power_op_via_admin(&set_mode)
        .await
        .unwrap()
        .contains("always"));
    server.await.unwrap();

    for command in [
        RemoteCommand {
            command: "set_mode".to_string(),
            ..Default::default()
        },
        RemoteCommand {
            command: "unknown".to_string(),
            ..Default::default()
        },
    ] {
        assert!(executor.execute_power_op_via_admin(&command).await.is_err());
    }

    let (port, server) = serve_single_http_response_with_status(
        "POST /_bifrost/api/power/off HTTP/1.1",
        "503 Service Unavailable",
        "temporarily unavailable",
    )
    .await;
    let executor = RemoteInvokeExecutor::new("127.0.0.1", port);
    let error = executor
        .execute_power_op_via_admin(&RemoteCommand {
            command: "off".to_string(),
            ..Default::default()
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("503 Service Unavailable"), "{error}");
    server.await.unwrap();
}

#[tokio::test]
async fn notify_remote_call_uses_admin_fallback_when_isolated() {
    let (port, server) = serve_single_http_response(
        "POST /_bifrost/api/power/remote-call HTTP/1.1",
        r#"{"mode":"auto","active":true}"#,
    )
    .await;
    let executor = RemoteInvokeExecutor::new("127.0.0.1", port);

    executor
        .notify_remote_call_via_admin()
        .await
        .expect("remote call keepawake notification through admin fallback");

    server.await.expect("fake admin server completes");
}

#[tokio::test]
async fn execute_power_op_status_returns_json_status() {
    use std::sync::Arc;

    let mut executor = new_executor();
    executor.keepawake_manager = Some(bifrost_power::KeepAwakeManager::new(
        bifrost_power::Mode::Off,
        Arc::new(bifrost_power::NoopPersister),
    ));

    let cmd = RemoteCommand {
        command: "status".to_string(),
        ..Default::default()
    };
    let body = executor.execute_power_op(&cmd).await.unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value.get("mode").and_then(|m| m.as_str()),
        Some(bifrost_power::Mode::Off.as_str())
    );
}

#[tokio::test]
async fn execute_file_op_unknown_operation_is_rejected() {
    let executor = new_executor();
    let cmd = RemoteCommand {
        command: "file.unknown".to_string(),
        kind: crate::types::CommandKind::File,
        ..Default::default()
    };
    let err = executor.execute_file_op(&cmd).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unknown file operation"), "msg={msg}");
}

#[test]
fn execute_file_read_with_absolute_temp_path_returns_json() {
    let _guard = crate::remote_shell_test_guard();
    let dir = tempfile::TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    let root = dir.path().join("remote-files");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    std::fs::create_dir_all(&root).expect("create root");
    bifrost_storage::set_data_dir(data_dir.clone());

    let file = root.join("hello.txt");
    std::fs::write(&file, b"hello ppe remote\n").expect("write fixture");
    let root_s = root
        .to_string_lossy()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    std::fs::write(
        data_dir.join("file-access.toml"),
        format!("[default]\nroots = [\"{root_s}\"]\nops = [\"read\"]\n"),
    )
    .expect("write file access config");
    crate::file_policy_store::invalidate_cache_pub();

    let executor = new_executor();
    let cmd = RemoteCommand {
        kind: crate::types::CommandKind::File,
        command: "file.read".to_string(),
        args_json: Some(
            serde_json::json!({
                "path": file.to_string_lossy(),
                "cwd": root.to_string_lossy(),
            })
            .to_string(),
        ),
        grant_id: Some("ppe-grant".to_string()),
        file_access: crate::types::FileAccessScope::Read,
        ..Default::default()
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("runtime");
    let body = runtime
        .block_on(executor.execute_file_op(&cmd))
        .expect("file read");
    let value: serde_json::Value = serde_json::from_str(&body).expect("json response");
    assert_eq!(value["size"], 17);
    assert_eq!(value["truncated"], false);
    assert!(value["sha256"].as_str().is_some());
    let content = value["content_b64"].as_str().expect("content_b64");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(content)
            .expect("decode content"),
        b"hello ppe remote\n"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn shell_process_group_guard_reaps_child_subprocesses_on_drop() {
    let mut cmd = TokioCommand::new("sh");
    cmd.args(["-c", "sleep 30 & echo $!; wait"]);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::null());
    cmd.stdin(Stdio::null());
    cmd.process_group(0);
    let mut child = cmd.spawn().expect("spawn sh");
    let guard = ShellProcessGroupGuard::new(child.id());

    let mut stdout = child.stdout.take().expect("stdout");
    let mut buf = [0u8; 64];
    let n = tokio::io::AsyncReadExt::read(&mut stdout, &mut buf)
        .await
        .expect("read child pid");
    let bg_pid: i32 = String::from_utf8_lossy(&buf[..n])
        .trim()
        .parse()
        .expect("parse background sleep pid");

    // Dropping the armed guard simulates remote Ctrl-C cancellation and must SIGKILL
    // both `sh` and its background `sleep 30` child in the process group.
    drop(guard);
    let _ = child.wait().await;

    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let mut gone = false;
    for _ in 0..40 {
        if unsafe { kill(bg_pid, 0) } != 0 {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        gone,
        "background child pid {bg_pid} should be reaped when process group guard drops"
    );
}

#[tokio::test]
async fn execute_computer_and_browser_ops_enforce_scopes() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 18800);

    let computer_status = RemoteCommand {
        kind: crate::types::CommandKind::ComputerUse,
        command: "status".to_string(),
        args_json: Some("{}".to_string()),
        computer_use: crate::types::AutomationScope::Observe,
        ..Default::default()
    };
    let resp = Box::pin(executor.execute(&computer_status))
        .await
        .expect("computer status");
    assert_eq!(resp.exit_code, 0);
    let parsed: serde_json::Value =
        serde_json::from_str(resp.stdout.as_deref().unwrap()).expect("json");
    assert_eq!(parsed["enabled"], true);

    let computer_click_denied = RemoteCommand {
        kind: crate::types::CommandKind::ComputerUse,
        command: "click".to_string(),
        args_json: Some(r#"{"x":10,"y":20}"#.to_string()),
        computer_use: crate::types::AutomationScope::Observe,
        ..Default::default()
    };
    let denied = Box::pin(executor.execute(&computer_click_denied))
        .await
        .expect("returns response");
    assert_eq!(denied.exit_code, 3);
    let denied_json = bifrost_automation::error::StructuredAutomationError::from_json_str(
        denied.stderr.as_deref().unwrap_or(""),
    )
    .expect("structured error json");
    assert_eq!(denied_json.error_code, "POLICY_DENIED");
    assert!(denied_json.message.contains("does not allow operation"));

    let browser_status = RemoteCommand {
        kind: crate::types::CommandKind::BrowserUse,
        command: "status".to_string(),
        args_json: Some("{}".to_string()),
        browser_use: crate::types::AutomationScope::Observe,
        ..Default::default()
    };
    let b_resp = Box::pin(executor.execute(&browser_status))
        .await
        .expect("browser status");
    assert_eq!(b_resp.exit_code, 0);
    let b_parsed: serde_json::Value =
        serde_json::from_str(b_resp.stdout.as_deref().unwrap()).expect("json");
    assert_eq!(b_parsed["enabled"], true);

    let browser_nav_denied = RemoteCommand {
        kind: crate::types::CommandKind::BrowserUse,
        command: "navigate".to_string(),
        args_json: Some(r#"{"url":"https://example.com"}"#.to_string()),
        browser_use: crate::types::AutomationScope::Observe,
        ..Default::default()
    };
    let b_denied = Box::pin(executor.execute(&browser_nav_denied))
        .await
        .expect("returns response");
    assert_eq!(b_denied.exit_code, 3);
    let b_denied_json = bifrost_automation::error::StructuredAutomationError::from_json_str(
        b_denied.stderr.as_deref().unwrap_or(""),
    )
    .expect("structured error json");
    assert_eq!(b_denied_json.error_code, "POLICY_DENIED");
    assert!(b_denied_json.message.contains("does not allow operation"));
}

#[tokio::test]
async fn execute_repl_enforces_both_orthogonal_scopes() {
    let executor = RemoteInvokeExecutor::new("127.0.0.1", 18801);

    let repl_failed = |resp: &RemoteInvokeResponse| -> bool {
        if resp.exit_code != 0 {
            return true;
        }
        let Some(raw) = resp.stdout.as_deref() else {
            return true;
        };
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) else {
            return true;
        };
        parsed.get("ok").and_then(serde_json::Value::as_bool) == Some(false)
            || parsed
                .get("error")
                .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.is_empty()))
    };

    // 1. repl_docs works over both ComputerUse and BrowserUse kinds.
    for kind in [
        crate::types::CommandKind::ComputerUse,
        crate::types::CommandKind::BrowserUse,
    ] {
        let docs_cmd = RemoteCommand {
            kind,
            command: "repl_docs".to_string(),
            args_json: Some(r#"{"topic":"all"}"#.to_string()),
            computer_use: crate::types::AutomationScope::Observe,
            browser_use: crate::types::AutomationScope::Observe,
            ..Default::default()
        };
        let resp = Box::pin(executor.execute(&docs_cmd))
            .await
            .expect("repl_docs response");
        assert_eq!(resp.exit_code, 0);
        let parsed: serde_json::Value =
            serde_json::from_str(resp.stdout.as_deref().unwrap()).expect("valid json");
        assert!(parsed.is_object());
    }

    // 2. computer_use=None + browser_use=None rejects REPL execution.
    let both_none = RemoteCommand {
        kind: crate::types::CommandKind::BrowserUse,
        command: "repl".to_string(),
        args_json: Some(r#"{"session_id":"exec-none","code":"1 + 1"}"#.to_string()),
        computer_use: crate::types::AutomationScope::None,
        browser_use: crate::types::AutomationScope::None,
        ..Default::default()
    };
    let resp = Box::pin(executor.execute(&both_none))
        .await
        .expect("repl response");
    assert!(
        repl_failed(&resp),
        "expected repl with both scopes=None to fail"
    );

    // 3. computer_use=Observe + browser_use=None allows computer.status(), denies computer.click() and browser.status().
    let comp_observe_ok = RemoteCommand {
        kind: crate::types::CommandKind::ComputerUse,
        command: "repl".to_string(),
        args_json: Some(
            r#"{"session_id":"exec-cobs","code":"computer.status().enabled"}"#.to_string(),
        ),
        computer_use: crate::types::AutomationScope::Observe,
        browser_use: crate::types::AutomationScope::None,
        ..Default::default()
    };
    let resp = Box::pin(executor.execute(&comp_observe_ok))
        .await
        .expect("computer.status via repl");
    assert_eq!(resp.exit_code, 0);

    let comp_control_denied = RemoteCommand {
        kind: crate::types::CommandKind::ComputerUse,
        command: "repl".to_string(),
        args_json: Some(
            r#"{"session_id":"exec-cobs","code":"computer.click({ x: 10, y: 20 })"}"#.to_string(),
        ),
        computer_use: crate::types::AutomationScope::Observe,
        browser_use: crate::types::AutomationScope::Control,
        ..Default::default()
    };
    let resp = Box::pin(executor.execute(&comp_control_denied))
        .await
        .expect("computer.click denied via repl");
    assert!(
        repl_failed(&resp),
        "expected computer.click to be denied under computer_use=Observe even when browser_use=Control"
    );

    let browser_none_denied = RemoteCommand {
        kind: crate::types::CommandKind::ComputerUse,
        command: "repl".to_string(),
        args_json: Some(r#"{"session_id":"exec-cobs","code":"browser.status()"}"#.to_string()),
        computer_use: crate::types::AutomationScope::Control,
        browser_use: crate::types::AutomationScope::None,
        ..Default::default()
    };
    let resp = Box::pin(executor.execute(&browser_none_denied))
        .await
        .expect("browser.status denied via repl");
    assert!(
        repl_failed(&resp),
        "expected browser.status to be denied under browser_use=None even when computer_use=Control"
    );

    // 4. computer_use=None + browser_use=Observe allows browser.status(), denies browser.navigate() and computer.status().
    let browser_observe_ok = RemoteCommand {
        kind: crate::types::CommandKind::BrowserUse,
        command: "repl".to_string(),
        args_json: Some(
            r#"{"session_id":"exec-bobs","code":"browser.status().enabled"}"#.to_string(),
        ),
        computer_use: crate::types::AutomationScope::None,
        browser_use: crate::types::AutomationScope::Observe,
        ..Default::default()
    };
    let resp = Box::pin(executor.execute(&browser_observe_ok))
        .await
        .expect("browser.status via repl");
    assert_eq!(resp.exit_code, 0);

    let browser_control_denied = RemoteCommand {
        kind: crate::types::CommandKind::BrowserUse,
        command: "repl".to_string(),
        args_json: Some(
            r#"{"session_id":"exec-bobs","code":"browser.navigate({ url: 'https://example.com' })"}"#
                .to_string(),
        ),
        computer_use: crate::types::AutomationScope::Control,
        browser_use: crate::types::AutomationScope::Observe,
        ..Default::default()
    };
    let resp = Box::pin(executor.execute(&browser_control_denied))
        .await
        .expect("browser.navigate denied via repl");
    assert!(
        repl_failed(&resp),
        "expected browser.navigate to be denied under browser_use=Observe even when computer_use=Control"
    );
}

#[tokio::test]
async fn emit_stdout_uses_one_mib_chunks_and_preserves_utf8_boundaries() {
    assert_eq!(MAX_STDOUT_CHUNK_BYTES, 1024 * 1024);
    assert!(split_utf8_chunks("", 16).is_empty());
    assert!(split_utf8_chunks("abc", 0).is_empty());

    // Multi-byte UTF-8 characters (3 bytes each) must never split mid-character.
    let utf8_chunks = split_utf8_chunks("你好世界", 5);
    assert_eq!(utf8_chunks, vec!["你", "好", "世", "界"]);
    // Single multi-byte char wider than max_bytes still makes forward progress.
    assert_eq!(split_utf8_chunks("你a", 2), vec!["你", "a"]);

    let executor = RemoteInvokeExecutor::new("127.0.0.1", 0);
    // 1.5 MiB ASCII payload should split into exactly 2 chunks (1 MiB + 0.5 MiB).
    let payload = "a".repeat(MAX_STDOUT_CHUNK_BYTES + 512 * 1024);
    let mut emitted: Vec<Vec<u8>> = Vec::new();
    let returned = executor
        .emit_stdout(
            &mut |chunk| {
                emitted.push(chunk);
                async { Ok(()) }
            },
            payload.clone(),
        )
        .await
        .expect("emit_stdout should succeed");
    assert_eq!(returned.len(), payload.len());
    assert_eq!(emitted.len(), 2);
    assert_eq!(emitted[0].len(), MAX_STDOUT_CHUNK_BYTES);
    assert_eq!(emitted[1].len(), 512 * 1024);
}

#[test]
fn resolve_browser_op_timeout_respects_command_args_and_bounds() {
    let mut cmd = RemoteCommand {
        kind: crate::types::CommandKind::BrowserUse,
        command: "state".to_string(),
        args_json: None,
        query: None,
        policy_id: None,
        exec_mode: None,
        argv: None,
        shell: None,
        command_text: None,
        cwd: None,
        env: None,
        stdin_mode: None,
        timeout_ms: Some(12_000),
        login: false,
        pty: None,
        output_mode: None,
        stream_mode: None,
        grant_id: None,
        caller_fingerprint: None,
        ssh_fingerprint: None,
        file_access: Default::default(),
        computer_use: Default::default(),
        browser_use: crate::types::AutomationScope::Observe,
    };
    assert_eq!(
        RemoteInvokeExecutor::resolve_browser_op_timeout(&cmd, &serde_json::json!({})),
        Duration::from_millis(12_000)
    );
    cmd.timeout_ms = None;
    assert_eq!(
        RemoteInvokeExecutor::resolve_browser_op_timeout(&cmd, &serde_json::json!({})),
        Duration::from_secs(45)
    );
    assert_eq!(
        RemoteInvokeExecutor::resolve_browser_op_timeout(
            &cmd,
            &serde_json::json!({ "timeout_ms": 5_000 })
        ),
        Duration::from_millis(20_000)
    );
    cmd.command = "downloads".to_string();
    assert_eq!(
        RemoteInvokeExecutor::resolve_browser_op_timeout(
            &cmd,
            &serde_json::json!({ "wait_ms": 2_000 })
        ),
        Duration::from_millis(17_000)
    );
    cmd.command = "repl".to_string();
    assert_eq!(
        RemoteInvokeExecutor::resolve_browser_op_timeout(&cmd, &serde_json::json!({})),
        Duration::from_secs(120)
    );
    assert_eq!(
        RemoteInvokeExecutor::resolve_browser_op_timeout(
            &cmd,
            &serde_json::json!({ "timeout_ms": 30_000 })
        ),
        Duration::from_secs(30)
    );
    let timeout_err =
        RemoteInvokeExecutor::browser_op_timeout_error("state", Duration::from_secs(30));
    assert!(timeout_err
        .to_string()
        .contains("browser 'state' timed out after 30000ms"));
}
