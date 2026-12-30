use super::*;
use crate::cli::RemoteCommands;
use parking_lot::Mutex;
use std::io;
use tempfile::tempdir;

type RecordedCall = (Option<String>, String, String, Value);

struct MockRemoteMcpExecutor {
    calls: Mutex<Vec<RecordedCall>>,
    fail_next: Mutex<Option<String>>,
}

impl MockRemoteMcpExecutor {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            fail_next: Mutex::new(None),
        }
    }
}

impl McpExecutor for MockRemoteMcpExecutor {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_computer_on(None, op, args)
    }

    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_browser_on(None, op, args)
    }

    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_repl_on(None, args)
    }

    fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_repl_docs_on(None, args)
    }

    fn list_devices<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        self.calls.lock().push((
            None,
            "devices".to_string(),
            "list_devices".to_string(),
            args.clone(),
        ));
        Box::pin(async move {
            Ok(json!({
                "default_target": "local",
                "local": { "id": "local", "computer_use_ready": true, "browser_connected": true },
                "remote_devices": [
                    { "id": "cli-mac-studio", "device_name": "mac-studio", "online": true, "status": "online" }
                ]
            }))
        })
    }

    fn execute_computer_on<'a>(
        &'a self,
        device: Option<&'a str>,
        op: &'a str,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.calls.lock().push((
            device.map(str::to_string),
            "computer".to_string(),
            op.to_string(),
            args.clone(),
        ));
        let fail = self.fail_next.lock().take();
        let op_owned = op.to_string();
        Box::pin(async move {
            if let Some(msg) = fail {
                return Err(msg);
            }
            if op_owned == "screenshot" {
                Ok(json!({
                    "mime_type": "image/png",
                    "data_base64": "iVBORw0KGgo=",
                    "width": 1280,
                    "height": 720,
                    "scale_x": 2.0,
                    "scale_y": 2.0
                }))
            } else {
                Ok(json!({
                    "ax_text": "[1] button \"Save\"",
                    "screenshot": { "mime_type": "image/png", "data_base64": "AAAA" }
                }))
            }
        })
    }

    fn execute_browser_on<'a>(
        &'a self,
        device: Option<&'a str>,
        op: &'a str,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.calls.lock().push((
            device.map(str::to_string),
            "browser".to_string(),
            op.to_string(),
            args.clone(),
        ));
        let fail = self.fail_next.lock().take();
        Box::pin(async move {
            if let Some(msg) = fail {
                return Err(msg);
            }
            Ok(json!({
                "tab_id": "t-remote",
                "mime_type": "image/png",
                "data_base64": "BBBB"
            }))
        })
    }

    fn execute_repl_on<'a>(
        &'a self,
        device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.calls.lock().push((
            device.map(str::to_string),
            "repl".to_string(),
            "repl".to_string(),
            args.clone(),
        ));
        let fail = self.fail_next.lock().take();
        Box::pin(async move {
            if let Some(msg) = fail {
                return Err(msg);
            }
            Ok(json!({
                "ok": true,
                "session_id": "default",
                "value": 42,
                "images": [
                    { "label": "before", "mime_type": "image/png", "data_base64": "IMG1==" },
                    { "label": "after", "mime_type": "image/jpeg", "data_base64": "IMG2==" }
                ]
            }))
        })
    }

    fn execute_repl_docs_on<'a>(
        &'a self,
        device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.calls.lock().push((
            device.map(str::to_string),
            "repl".to_string(),
            "repl_docs".to_string(),
            args.clone(),
        ));
        Box::pin(async move { Ok(json!({ "topic": "all", "globals": ["computer", "browser"] })) })
    }
}

#[test]
fn resolves_local_vs_remote_mcp_mode() {
    let base_opts = RemoteOptions {
        relay_url: "https://relay.example.com".to_string(),
        client_id: None,
        allow_insecure_http: false,
        action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
            Box::default(),
        )),
    };

    assert!(resolve_mcp_remote_options(&RemoteMcpArgs::default(), Some(&base_opts)).is_none());
    assert!(resolve_mcp_remote_options(&RemoteMcpArgs::default(), None).is_none());

    let with_target = RemoteMcpArgs {
        target: Some("mac-studio".to_string()),
        ..Default::default()
    };
    let resolved = resolve_mcp_remote_options(&with_target, Some(&base_opts)).unwrap();
    assert_eq!(resolved.relay_url, "https://relay.example.com");
    assert_eq!(resolved.client_id.as_deref(), Some("mac-studio"));

    let with_remote_flag = RemoteMcpArgs {
        remote: true,
        ..Default::default()
    };
    let resolved = resolve_mcp_remote_options(&with_remote_flag, Some(&base_opts)).unwrap();
    assert!(resolved.client_id.is_none());

    let parent_with_client = RemoteOptions {
        relay_url: "https://relay.example.com".to_string(),
        client_id: Some("parent-client".to_string()),
        allow_insecure_http: false,
        action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
            Box::default(),
        )),
    };
    let resolved =
        resolve_mcp_remote_options(&RemoteMcpArgs::default(), Some(&parent_with_client)).unwrap();
    assert_eq!(resolved.client_id.as_deref(), Some("parent-client"));

    // Explicit --target overrides parent --client-id.
    let resolved = resolve_mcp_remote_options(&with_target, Some(&parent_with_client)).unwrap();
    assert_eq!(resolved.client_id.as_deref(), Some("mac-studio"));

    // Explicit --local forces local mode even when parent --client-id is set.
    let forced_local = RemoteMcpArgs {
        local: true,
        ..Default::default()
    };
    assert!(resolve_mcp_remote_options(&forced_local, Some(&parent_with_client)).is_none());
}

#[tokio::test]
async fn mcp_remote_executor_dispatches_and_lifts_image_blocks() {
    let mock = MockRemoteMcpExecutor::new();

    // Direct screenshot payload lifts into native MCP image block.
    let shot = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": { "name": "computer_screenshot", "arguments": { "app": "Notes" } }
        }),
        &mock,
        None,
    )
    .await
    .unwrap();
    assert_eq!(shot["result"]["isError"], false);
    let content = shot["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["data"], "iVBORw0KGgo=");
    assert_eq!(content[1]["mimeType"], "image/png");

    // Nested state screenshot payload lifts into text + json + image blocks.
    let state = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "computer_state", "arguments": { "query": "Save", "max_depth": 6 } }
        }),
        &mock,
        None,
    )
    .await
    .unwrap();
    assert_eq!(state["result"]["isError"], false);
    let content = state["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(content[0]["text"], "[1] button \"Save\"");
    assert_eq!(content[2]["type"], "image");
    assert_eq!(content[2]["data"], "AAAA");

    // Browser call forwards endpoint_override and lifts image block.
    let browser = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": { "name": "browser_screenshot", "arguments": { "full_page": true } }
        }),
        &mock,
        Some("http://127.0.0.1:9222"),
    )
    .await
    .unwrap();
    assert_eq!(browser["result"]["isError"], false);
    let bcontent = browser["result"]["content"].as_array().unwrap();
    assert_eq!(bcontent[1]["type"], "image");
    assert_eq!(bcontent[1]["data"], "BBBB");

    // Error propagation surfaces as MCP isError = true.
    *mock.fail_next.lock() = Some("remote grant denied".to_string());
    let err_resp = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": { "name": "computer_click", "arguments": { "element_index": 1 } }
        }),
        &mock,
        None,
    )
    .await
    .unwrap();
    assert_eq!(err_resp["result"]["isError"], true);
    assert_eq!(
        err_resp["result"]["content"][0]["text"],
        "remote grant denied"
    );

    // Verify dispatch for CUA & BUA MCP tools.
    let dispatch_cases = [
        ("computer_launch_app", r#"{"app":"com.apple.Notes"}"#),
        ("computer_mouse_move", r#"{"x":10,"y":20,"relative":false}"#),
        (
            "computer_window_manage",
            r#"{"app":"Safari","focus":true,"width":1024}"#,
        ),
        ("computer_clear_app_approval", r#"{"app":"Notes"}"#),
        ("browser_activate_tab", r#"{"tab_id":"t1"}"#),
        ("browser_back", r#"{"tab_id":"t1"}"#),
        ("browser_forward", r#"{"tab_id":"t1"}"#),
        (
            "browser_reload",
            r#"{"ignore_cache":true,"wait_until":"load"}"#,
        ),
        (
            "browser_extract_content",
            r#"{"selector":"main","max_chars":2000}"#,
        ),
        (
            "browser_downloads",
            r#"{"download_dir":"./dl","wait_ms":500}"#,
        ),
        (
            "browser_cookies",
            r#"{"action":"get","domain":"example.com"}"#,
        ),
        (
            "browser_storage",
            r#"{"kind":"local","action":"get","key":"token"}"#,
        ),
        ("computer_drag_start", r#"{"x":10,"y":20}"#),
        ("computer_drag_move", r#"{"x":30,"y":40,"steps":5}"#),
        ("computer_drag_end", r#"{"x":50,"y":60}"#),
        ("computer_clipboard_get", r#"{}"#),
        (
            "computer_clipboard_set",
            r#"{"text":"hello","html":"<b>hello</b>"}"#,
        ),
        (
            "computer_batch",
            r#"{"steps":[{"command":"status","args":{}}],"stop_on_error":true}"#,
        ),
        (
            "browser_set_viewport",
            r#"{"width":390,"height":844,"color_scheme":"dark"}"#,
        ),
        (
            "browser_print_pdf",
            r#"{"landscape":true,"print_background":false}"#,
        ),
        (
            "browser_wait_for_response",
            r#"{"url_pattern":"/api/ok","status":200,"include_body":true}"#,
        ),
        ("browser_profiles", r#"{}"#),
        ("browser_claim_tab", r#"{"tab_id":"t1"}"#),
        ("browser_release_tab", r#"{"tab_id":"t1"}"#),
        ("browser_finalize_tabs", r#"{}"#),
        (
            "browser_history",
            r#"{"scope":"browser","query":"example","limit":10,"tab_id":"t1"}"#,
        ),
        (
            "browser_batch",
            r#"{"steps":[{"command":"tabs","args":{}}],"stop_on_error":false}"#,
        ),
    ];
    for (idx, (tool_name, raw_args)) in dispatch_cases.into_iter().enumerate() {
        let (expected_kind, expected_op) = tool_name.split_once('_').unwrap();
        let args: Value = serde_json::from_str(raw_args).unwrap();
        let resp = handle_mcp_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 14 + idx,
                "method": "tools/call",
                "params": { "name": tool_name, "arguments": args }
            }),
            &mock,
            None,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], false, "failed for {tool_name}");
        let recorded = mock.calls.lock();
        let last = recorded.last().unwrap();
        assert_eq!(last.1, expected_kind);
        assert_eq!(last.2, expected_op);
    }

    let recorded = mock.calls.lock();
    assert_eq!(recorded.len(), 31);
    assert_eq!(recorded[0].1, "computer");
    assert_eq!(recorded[0].2, "screenshot");
    assert_eq!(recorded[0].3["app"], "Notes");
    assert_eq!(recorded[2].1, "browser");
    assert_eq!(recorded[2].2, "screenshot");
    assert_eq!(recorded[2].3["endpoint"], "http://127.0.0.1:9222");
}

#[tokio::test]
async fn mcp_protocol_initialize_list_call_and_image_blocks() {
    let dir = tempdir().unwrap();
    let exec = LocalMcpExecutor(AutomationManager::new(dir.path().to_path_buf(), None));

    assert!(handle_mcp_request(
        &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        &exec,
        None
    )
    .await
    .is_none());

    let init = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        init["result"]["serverInfo"]["name"],
        "bifrost-remote-automation"
    );

    let list = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        &exec,
        None,
    )
    .await
    .unwrap();
    let tools = list["result"]["tools"].as_array().unwrap();
    for required_tool in [
        "list_devices",
        "automation_repl",
        "automation_docs",
        "computer_apps",
        "computer_state",
        "computer_screenshot",
        "computer_launch_app",
        "computer_mouse_move",
        "computer_window_manage",
        "computer_click",
        "computer_set_value",
        "computer_perform_action",
        "computer_perform_secondary_action",
        "computer_select_text",
        "computer_scroll",
        "computer_drag_start",
        "computer_drag_move",
        "computer_drag_end",
        "computer_clipboard_get",
        "computer_clipboard_set",
        "computer_batch",
        "computer_key_down",
        "computer_key_up",
        "computer_approve_app",
        "computer_deny_app",
        "computer_clear_app_approval",
        "computer_abort",
        "browser_tabs",
        "browser_profiles",
        "browser_claim_tab",
        "browser_release_tab",
        "browser_finalize_tabs",
        "browser_activate_tab",
        "browser_back",
        "browser_forward",
        "browser_history",
        "browser_reload",
        "browser_set_viewport",
        "browser_print_pdf",
        "browser_state",
        "browser_extract_content",
        "browser_downloads",
        "browser_cookies",
        "browser_storage",
        "browser_hover",
        "browser_drag",
        "browser_select_text",
        "browser_select_option",
        "browser_upload_file",
        "browser_handle_dialog",
        "browser_wait_for",
        "browser_wait_for_response",
        "browser_console",
        "browser_batch",
    ] {
        assert!(
            tools.iter().any(|t| t["name"] == required_tool),
            "missing MCP tool schema: {required_tool}"
        );
    }

    let find_props = |tool_name: &str| {
        &tools.iter().find(|t| t["name"] == tool_name).unwrap()["inputSchema"]["properties"]
    };
    assert!(find_props("automation_repl").get("device").is_some());
    assert!(find_props("automation_repl").get("target").is_none());
    assert!(find_props("computer_status").get("device").is_some());
    assert!(find_props("browser_status").get("device").is_some());
    assert!(find_props("browser_status").get("target").is_none());

    let devices_call = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"list_devices","arguments":{"probe_remote":false}}}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(devices_call["result"]["isError"], false);
    let devices_json: Value = serde_json::from_str(
        devices_call["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .expect("compact json");
    assert_eq!(devices_json["default_target"], "local");

    let call = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_status","arguments":{}}}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(call["result"]["isError"], false);

    let bcall = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_status","arguments":{}}}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(bcall["result"]["isError"], false);

    let unknown = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"does_not_exist","arguments":{}}}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(unknown["result"]["isError"], true);

    let unknown_method = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":6,"method":"foo/bar"}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(unknown_method["error"]["code"], -32601);

    let ping = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":7,"method":"ping"}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(ping["result"], json!({}));

    let with_ep = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"browser_status","arguments":null}}),
        &exec,
        Some("http://127.0.0.1:9222"),
    )
    .await
    .unwrap();
    assert_eq!(with_ep["result"]["isError"], false);

    let comp_err = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"computer_nonexistent","arguments":{"app":"Notes"}}}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(comp_err["result"]["isError"], true);

    let brow_err = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"browser_nonexistent","arguments":123}}),
        &exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(brow_err["result"]["isError"], true);
}

#[tokio::test]
async fn mcp_io_loop_and_content_formatting_edge_cases() {
    let mock = MockRemoteMcpExecutor::new();

    let _ = handle_mcp_request(
        &json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "browser_status",
                "arguments": { "endpoint": "http://127.0.0.1:9333" }
            }
        }),
        &mock,
        Some("http://127.0.0.1:9222"),
    )
    .await
    .unwrap();
    assert_eq!(
        mock.calls.lock().last().unwrap().3["endpoint"],
        "http://127.0.0.1:9333"
    );

    let top_default_mime = format_mcp_tool_content(json!({
        "ax_text": "[1] input",
        "data_base64": "CCCC"
    }));
    assert_eq!(top_default_mime.len(), 3);
    assert_eq!(top_default_mime[2]["mimeType"], "image/png");

    let nested_default_mime = format_mcp_tool_content(json!({
        "ax_text": "[2] link",
        "screenshot": { "data_base64": "DDDD" }
    }));
    assert_eq!(nested_default_mime.len(), 3);
    assert_eq!(nested_default_mime[2]["data"], "DDDD");

    let shot_no_b64 = format_mcp_tool_content(json!({
        "screenshot": { "width": 800 }
    }));
    assert_eq!(shot_no_b64.len(), 1);

    let pdf_payload = format_mcp_tool_content(json!({
        "mime_type": "application/pdf",
        "data_base64": "JVBERi0xLjQK"
    }));
    assert_eq!(pdf_payload.len(), 1);
    assert_eq!(pdf_payload[0]["type"], "text");

    let non_obj = format_mcp_tool_content(json!(["plain", "array"]));
    assert_eq!(non_obj.len(), 1);

    let input = [
        "",
        "   ",
        "{malformed json",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"unknown/method"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_screenshot","arguments":{}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}"#,
    ]
    .join("\n");

    let mut out = Vec::<u8>::new();
    run_mcp_io_loop(io::Cursor::new(input.as_bytes()), &mut out, &mock, None)
        .await
        .expect("io loop succeeds");

    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[0]["error"]["code"], -32700);
    assert_eq!(lines[1]["id"], 1);
    assert_eq!(lines[2]["error"]["code"], -32601);
    assert_eq!(lines[3]["result"]["isError"], false);
    assert_eq!(lines[4]["result"]["isError"], true);

    let remote_exec = RemoteMcpExecutor(RemoteOptions {
        relay_url: "://invalid-relay-url".to_string(),
        client_id: Some("test-client".to_string()),
        allow_insecure_http: false,
        action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
            Box::default(),
        )),
    });
    assert!(remote_exec
        .execute_computer("status", &json!({}))
        .await
        .is_err());
    assert!(remote_exec
        .execute_browser("status", &json!({}))
        .await
        .is_err());
    assert!(remote_exec
        .execute_repl(&json!({ "code": "1+1" }))
        .await
        .is_err());
    assert!(remote_exec
        .execute_repl_docs(&json!({ "topic": "all" }))
        .await
        .is_err());
}

#[tokio::test]
async fn mcp_repl_mode_cross_device_routing_and_self_healing_errors() {
    let mock = MockRemoteMcpExecutor::new();

    // --mode repl exposes exactly 5 lean tools (including list_devices).
    let repl_list = handle_mcp_request_with_mode(
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        &mock,
        None,
        "repl",
    )
    .await
    .unwrap();
    let repl_names: Vec<&str> = repl_list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(
        repl_names,
        vec![
            "list_devices",
            "automation_repl",
            "automation_docs",
            "computer_status",
            "browser_status",
            "remote_file",
            "remote_exec",
            "remote_job",
        ]
    );

    // --mode full exposes list_devices + automation_repl + automation_docs + full toolset.
    let full_tools = mcp_tools_schema_for_mode("full");
    let full_arr = full_tools.as_array().unwrap();
    assert!(full_arr.len() > 60);
    assert!(full_arr.iter().any(|t| t["name"] == "list_devices"));

    // Cross-device `device` & `target` parameters are extracted, forwarded to executor, and stripped from inner args.
    let repl_resp = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "automation_repl",
                "arguments": { "device": "mac-studio", "code": "emitImage('a')" }
            }
        }),
        &mock,
        Some("http://127.0.0.1:9222"),
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(repl_resp["result"]["isError"], false);
    let content = repl_resp["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 3);
    assert_eq!(
        content[1],
        json!({ "type": "image", "data": "IMG1==", "mimeType": "image/png" })
    );
    {
        let calls = mock.calls.lock();
        let last = calls.last().unwrap();
        assert_eq!(last.0.as_deref(), Some("mac-studio"));
        assert!(last.3.get("device").is_none());
        assert_eq!(last.3["endpoint"], "http://127.0.0.1:9222");
    }

    let docs_resp = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "automation_docs", "arguments": { "target": "local", "topic": "browser" } }
        }),
        &mock,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(docs_resp["result"]["isError"], false);
    assert_eq!(
        mock.calls.lock().last().unwrap().0.as_deref(),
        Some("local")
    );

    // list_devices dispatch.
    let dev_resp = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": { "name": "list_devices", "arguments": {} }
        }),
        &mock,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(dev_resp["result"]["isError"], false);
    assert!(dev_resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("mac-studio"));

    // Self-healing error enrichment covers missing device, permissions, CDP/extension, abort, and per-app approval.
    let no_conn = enrich_mcp_error_guidance("browser_tabs", "no saved connection".to_string());
    assert!(no_conn.contains("list_devices"));
    assert!(no_conn.contains("bifrost remote conn up"));

    let perm = enrich_mcp_error_guidance(
        "computer_state",
        "permission denied: missing macOS Accessibility permission".to_string(),
    );
    assert!(perm.contains("bifrost remote setup --install-helper"));

    let cdp = enrich_mcp_error_guidance(
        "browser_tabs",
        "CDP version probe failed: connection refused".to_string(),
    );
    assert!(cdp.contains("bifrost browser status"));
    assert!(cdp.contains("bifrost browser launch"));

    let aborted =
        enrich_mcp_error_guidance("computer_click", "automation aborted: esc".to_string());
    assert!(aborted.contains("bifrost computer abort --reset"));

    let approval = enrich_mcp_error_guidance(
        "computer_activate",
        "policy denied: per-app approval required".to_string(),
    );
    assert!(approval.contains("bifrost computer approve-app"));

    // Already-enriched errors are not duplicated.
    assert_eq!(enrich_mcp_error_guidance("browser_tabs", cdp.clone()), cdp);

    // UnifiedMcpExecutor routes local, remote override, and explicit local override accurately.
    let dir = tempdir().unwrap();
    let default_remote = RemoteOptions {
        relay_url: "://invalid-relay".to_string(),
        client_id: Some("remote-box".to_string()),
        allow_insecure_http: false,
        action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
            Box::default(),
        )),
    };
    let unified = UnifiedMcpExecutor::new(
        AutomationManager::new(dir.path().to_path_buf(), None),
        Some(default_remote),
        "://invalid-relay".to_string(),
    );
    assert!(unified.resolve_remote_for_device(Some("local")).is_none());
    assert!(unified
        .resolve_remote_for_device(Some("localhost"))
        .is_none());
    assert_eq!(
        unified
            .resolve_remote_for_device(Some("other-mac"))
            .unwrap()
            .client_id
            .as_deref(),
        Some("other-mac")
    );
    assert_eq!(
        unified
            .resolve_remote_for_device(None)
            .unwrap()
            .client_id
            .as_deref(),
        Some("remote-box")
    );

    // Explicit `device: "local"` succeeds locally even when default is remote.
    let local_override = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": { "name": "automation_repl", "arguments": { "device": "local", "session_id": "u-local", "code": "21 * 2" } }
        }),
        &unified,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(local_override["result"]["isError"], false);

    let local_docs = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": { "name": "automation_docs", "arguments": { "device": "local", "topic": "all" } }
        }),
        &unified,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(local_docs["result"]["isError"], false);

    let unified_devices = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "list_devices", "arguments": { "probe_remote": false } }
        }),
        &unified,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(unified_devices["result"]["isError"], false);
    let unified_json: Value = serde_json::from_str(
        unified_devices["result"]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .expect("compact json");
    assert_eq!(unified_json["default_target"], "remote-box");

    // Exercise UnifiedMcpExecutor direct trait methods (local & remote branches) + default McpExecutor methods.
    let unified_local = UnifiedMcpExecutor::new(
        AutomationManager::new(dir.path().to_path_buf(), None),
        None,
        "://invalid-relay".to_string(),
    );
    assert!(unified_local
        .execute_computer("status", &json!({}))
        .await
        .is_ok());
    assert!(unified_local
        .execute_browser("status", &json!({}))
        .await
        .is_ok());
    assert!(unified_local
        .execute_repl(&json!({ "session_id": "u2", "code": "2+2" }))
        .await
        .is_ok());
    assert!(unified_local
        .execute_repl_docs(&json!({ "topic": "browser" }))
        .await
        .is_ok());

    assert!(unified_local
        .execute_computer_on(Some("missing-box"), "status", &json!({}))
        .await
        .is_err());
    assert!(unified_local
        .execute_browser_on(Some("missing-box"), "status", &json!({}))
        .await
        .is_err());
    assert!(unified_local
        .execute_repl_on(Some("missing-box"), &json!({ "code": "1" }))
        .await
        .is_err());
    assert!(unified_local
        .execute_repl_docs_on(Some("missing-box"), &json!({ "topic": "all" }))
        .await
        .is_err());

    let remote_only = RemoteMcpExecutor(RemoteOptions {
        relay_url: "://invalid-relay".to_string(),
        client_id: Some("x".to_string()),
        allow_insecure_http: false,
        action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
            Box::default(),
        )),
    });
    let default_devices = remote_only.list_devices(&json!({})).await.unwrap();
    assert_eq!(default_devices["default_target"], "local");
    assert!(remote_only
        .execute_repl_on(None, &json!({ "code": "1" }))
        .await
        .is_err());
    assert!(remote_only
        .execute_repl_docs_on(None, &json!({ "topic": "all" }))
        .await
        .is_err());

    // Verify enrich_mcp_error_guidance preserves errors that already include CLI setup commands.
    let existing_setup =
        "permission denied: Accessibility permission missing. Run `bifrost remote setup`."
            .to_string();
    assert_eq!(
        enrich_mcp_error_guidance("computer_state", existing_setup.clone()),
        existing_setup
    );
    let existing_browser =
        "extension bridge not running; run `bifrost browser status`.".to_string();
    assert_eq!(
        enrich_mcp_error_guidance("browser_tabs", existing_browser.clone()),
        existing_browser
    );
}

#[test]
fn bug04_mcp_tool_content_deduplicates_ax_text_and_strips_redundant_snapshot_by_default() {
    let elements: Vec<Value> = (1..=120)
        .map(|i| {
            json!({
                "index": i,
                "depth": 2,
                "role": "button",
                "name": format!("Action Button #{i}"),
                "bounds": { "x": i * 10, "y": 40, "width": 80, "height": 24 },
                "backend_id": format!("{}", 1000 + i)
            })
        })
        .collect();
    let raw_state = json!({
        "tab_id": "901",
        "title": "Dashboard",
        "url": "https://example.com/dashboard",
        "ax_text": "[no AX changes since last snapshot]",
        "is_diff": true,
        "element_count": 120,
        "focused_element": 1,
        "snapshot": {
            "title": "Dashboard",
            "url": "https://example.com/dashboard",
            "elements": elements
        }
    });
    let bloated_bytes = serde_json::to_string_pretty(&raw_state).unwrap().len();

    let blocks = format_mcp_tool_content(raw_state.clone());
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[0]["text"], "[no AX changes since last snapshot]");

    let meta_str = blocks[1]["text"].as_str().unwrap();
    let meta: Value = serde_json::from_str(meta_str).unwrap();
    assert!(
        meta.get("ax_text").is_none(),
        "ax_text must never be duplicated in JSON block 1"
    );
    assert!(
        meta.get("snapshot").is_none(),
        "redundant snapshot must be stripped in default MCP output"
    );
    assert_eq!(meta["is_diff"], true);
    assert_eq!(meta["element_count"], 120);

    let compact_bytes =
        blocks[0]["text"].as_str().unwrap().len() + blocks[1]["text"].as_str().unwrap().len();
    assert!(
        compact_bytes * 10 < bloated_bytes,
        "MCP diff content ({compact_bytes} B) must slash bloated payload ({bloated_bytes} B) by >90%"
    );

    // Explicit `keep_snapshot = true` preserves `snapshot` while still deduplicating `ax_text`.
    let kept = format_mcp_tool_content_with_options(raw_state, true);
    assert_eq!(kept.len(), 2);
    let kept_meta: Value = serde_json::from_str(kept[1]["text"].as_str().unwrap()).unwrap();
    assert!(kept_meta.get("ax_text").is_none());
    assert!(kept_meta.get("snapshot").is_some());
}

#[tokio::test]
async fn bug04_mcp_handle_request_honors_include_snapshot_flag() {
    let mock = MockRemoteMcpExecutor::new();
    let resp = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": {
                "name": "computer_state",
                "arguments": { "include_snapshot": true }
            }
        }),
        &mock,
        None,
        "full",
    )
    .await
    .unwrap();
    assert_eq!(resp["result"]["isError"], false);
    assert_eq!(
        mock.calls.lock().last().unwrap().3["include_snapshot"],
        true
    );
}

#[test]
fn bug11_bug13_bug17_mcp_schemas_expose_selector_and_locked_screen_guidance_is_accurate() {
    let tools = mcp_tools_schema_for_mode("full");
    let tools_arr = tools.as_array().expect("tools array");
    for tool_name in ["browser_press_key", "browser_scroll"] {
        let tool = tools_arr
            .iter()
            .find(|t| t["name"] == tool_name)
            .expect("tool present");
        assert_eq!(
            tool["inputSchema"]["properties"]["selector"]["type"], "string",
            "{tool_name} must accept selector"
        );
    }

    let locked = enrich_mcp_error_guidance(
        "computer_click",
        "permission denied: macOS screen is locked; unlock device before Computer Use".to_string(),
    );
    assert!(locked.contains("Unlock the macOS screen"));
    assert!(
        !locked.contains("--install-helper"),
        "locked screen guidance must not suggest installing helper: {locked}"
    );
}

#[tokio::test]
async fn mcp_observability_pdf_offload_32kb_cap_batch_is_error_and_structured_errors() {
    use base64::Engine as _;

    // 1. PDF base64 is offloaded to disk by default (OBS-P0-09), keeping MCP text tiny!
    let dir = tempdir().unwrap();
    let pdf_out = dir.path().join("out.pdf");
    let raw_pdf = b"%PDF-1.4\nhello pdf bytes\n%%EOF";
    let b64 = base64::engine::general_purpose::STANDARD.encode(raw_pdf);
    let blocks = format_mcp_tool_content_with_pdf(
        json!({
            "tab_id": "t1",
            "mime_type": "application/pdf",
            "data_base64": b64,
            "byte_length": raw_pdf.len(),
        }),
        false,
        Some(pdf_out.to_str().unwrap()),
        false,
    );
    assert_eq!(blocks.len(), 1);
    let txt = blocks[0]["text"].as_str().unwrap();
    assert!(
        !txt.contains("data_base64"),
        "must not dump PDF base64 into MCP text"
    );
    let parsed: Value = serde_json::from_str(txt).unwrap();
    assert_eq!(parsed["saved_to"], pdf_out.display().to_string());
    assert_eq!(parsed["byte_length"], raw_pdf.len());
    assert_eq!(std::fs::read(&pdf_out).unwrap(), raw_pdf);

    // 2. Global 32 KiB text cap truncates oversized payloads with explicit hint (OBS-P0-09).
    let huge = "x".repeat(60_000);
    let cap_blocks = format_mcp_tool_content(json!({ "result": huge }));
    let cap_txt = cap_blocks[0]["text"].as_str().unwrap();
    assert!(cap_txt.len() <= MAX_MCP_TEXT_BYTES + 256);
    assert!(cap_txt.contains("truncated"));

    // 3. Batch partial failure (`ok: false`) sets MCP `isError: true` (OBS-P0-05).
    struct BatchFailExec;
    impl McpExecutor for BatchFailExec {
        fn execute_computer<'a>(&'a self, _: &'a str, _: &'a Value) -> McpExecFuture<'a> {
            Box::pin(async {
                Ok(json!({
                    "ok": false,
                    "total": 2,
                    "completed": 1,
                    "failed_index": 1,
                    "results": [{"index": 0, "ok": true}, {"index": 1, "ok": false, "error_code": "APP_NOT_FOUND"}]
                }))
            })
        }
        fn execute_browser<'a>(&'a self, _: &'a str, _: &'a Value) -> McpExecFuture<'a> {
            Box::pin(async {
                Ok(
                    json!({ "ok": false, "total": 2, "completed": 0, "failed_index": 0, "skipped_indices": [1], "results": [] }),
                )
            })
        }
        fn execute_repl<'a>(&'a self, _: &'a Value) -> McpExecFuture<'a> {
            Box::pin(async { Ok(json!({})) })
        }
        fn execute_repl_docs<'a>(&'a self, _: &'a Value) -> McpExecFuture<'a> {
            Box::pin(async { Ok(json!({})) })
        }
    }

    let c_batch = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"computer_batch","arguments":{"steps":[]}}}),
        &BatchFailExec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(c_batch["result"]["isError"], true);

    let b_batch = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_batch","arguments":{"steps":[]}}}),
        &BatchFailExec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(b_batch["result"]["isError"], true);

    // 4. Structured error JSON passes through enrich_mcp_error_guidance losslessly (OBS-P0-07).
    let local_exec = LocalMcpExecutor(AutomationManager::new(dir.path().to_path_buf(), None));
    let err_call = handle_mcp_request(
        &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"automation_repl","arguments":{"code":"const x = ;"}}}),
        &local_exec,
        None,
    )
    .await
    .unwrap();
    assert_eq!(err_call["result"]["isError"], true);
    let err_text = err_call["result"]["content"][0]["text"].as_str().unwrap();
    let err_s = bifrost_automation::error::StructuredAutomationError::from_json_str(err_text)
        .expect("structured JSON error");
    assert_eq!(err_s.error_code, "REPL_SYNTAX_ERROR");
    assert!(err_s.hint.is_some());

    // 5. PDF offload edge cases: inline_base64=true, invalid base64, unwritable output path,
    // and multi-byte UTF-8 boundary truncation (OBS-P0-09).
    let sample_pdf_b64 = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4\n%%EOF\n");
    let inline_blocks = format_mcp_tool_content_with_pdf(
        json!({ "mime_type": "application/pdf", "data_base64": sample_pdf_b64 }),
        false,
        None,
        true,
    );
    assert!(inline_blocks[0]["text"]
        .as_str()
        .unwrap()
        .contains(&sample_pdf_b64));

    let bad_b64_blocks = format_mcp_tool_content_with_pdf(
        json!({ "mime_type": "application/pdf", "data_base64": "!!!not-base64!!!" }),
        false,
        None,
        false,
    );
    assert!(bad_b64_blocks[0]["text"]
        .as_str()
        .unwrap()
        .contains("not-base64"));

    // Directory path cannot be written as a file -> surfaces offload_error and strips base64.
    let dir_path_str = dir.path().to_string_lossy().to_string();
    let err_offload_blocks = format_mcp_tool_content_with_pdf(
        json!({ "mime_type": "application/pdf", "data_base64": sample_pdf_b64 }),
        false,
        Some(&dir_path_str),
        false,
    );
    let err_offload_json: Value =
        serde_json::from_str(err_offload_blocks[0]["text"].as_str().unwrap()).unwrap();
    assert!(err_offload_json.get("data_base64").is_none());
    assert!(err_offload_json["offload_error"]
        .as_str()
        .unwrap()
        .contains("failed to write PDF"));

    let multibyte = "中文测试字符".repeat(5_000);
    let mb_blocks = format_mcp_tool_content(json!({ "text": multibyte }));
    let mb_text = mb_blocks[0]["text"].as_str().unwrap();
    assert!(mb_text.len() <= MAX_MCP_TEXT_BYTES);
    let mb_parsed: Value =
        serde_json::from_str(mb_text).expect("truncated block must stay valid JSON");
    assert_eq!(mb_parsed["truncated"], true);
    assert!(mb_parsed["original_bytes"].as_u64().unwrap() > MAX_MCP_TEXT_BYTES as u64);
    assert!(mb_parsed["preview"].as_str().is_some());
}

#[test]
fn annotate_mcp_error_surfaces_launch_helper_guidance_for_helper_not_running() {
    let bare = enrich_mcp_error_guidance(
        "computer_state",
        "Bifrost Computer Use.app is not running".to_string(),
    );
    assert!(
        bare.contains("bifrost remote setup --launch-helper --open"),
        "expected unified launch-helper guidance, got: {bare}"
    );
    let already = enrich_mcp_error_guidance(
        "computer_click",
        "Bifrost Computer Use.app is not running. Run `bifrost remote setup --launch-helper --open`."
            .to_string(),
    );
    assert!(!already.contains("Next step:"));
}

#[tokio::test]
async fn mcp_hardening_image_budget_valid_json_truncation_repl_pdf_fallback_and_cancel() {
    use base64::Engine as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    // 1. Valid JSON truncation under 32 KiB even for escape-heavy payloads.
    let escape_heavy = "\"\\\n\t".repeat(15_000);
    let truncated_esc = truncate_mcp_text_block(escape_heavy);
    assert!(truncated_esc.len() <= MAX_MCP_TEXT_BYTES);
    let parsed_esc: Value =
        serde_json::from_str(&truncated_esc).expect("escape-heavy truncation must stay valid JSON");
    assert_eq!(parsed_esc["truncated"], true);
    assert!(parsed_esc["omitted_bytes"].as_u64().unwrap() > 0);
    assert!(parsed_esc["tail_preview"].as_str().is_some());

    // 2. Inline image budget caps total bytes <= limit, emits warning & summary, and handles omission.
    let big_b64 = "A".repeat(700_000);
    let multi_img_payload = json!({
        "session_id": "s1",
        "images": [
            { "mime_type": "image/jpeg", "data_base64": big_b64 },
            { "mime_type": "image/jpeg", "data_base64": big_b64 },
            { "mime_type": "image/jpeg", "data_base64": big_b64 },
            { "mime_type": "image/jpeg", "data_base64": big_b64 },
        ]
    });
    let img_blocks = format_mcp_tool_content(multi_img_payload);
    let summary_json: Value =
        serde_json::from_str(img_blocks[0]["text"].as_str().unwrap()).unwrap();
    assert!(summary_json["image_budget_warning"]
        .as_str()
        .unwrap()
        .contains("exceeded"));
    assert_eq!(summary_json["inline_images_summary"]["total"], 4);
    assert!(
        summary_json["inline_images_summary"]["omitted"]
            .as_u64()
            .unwrap()
            >= 1
    );
    let total_returned_b64: usize = img_blocks
        .iter()
        .filter(|b| b["type"] == "image")
        .map(|b| b["data"].as_str().unwrap().len())
        .sum();
    assert!(total_returned_b64 <= MAX_MCP_INLINE_IMAGE_BYTES);

    // Also test non-object summary value wrapping in enforce_mcp_image_budget_with_cap.
    let mut raw_imgs = vec![
        ("image/jpeg".to_string(), "B".repeat(120)),
        ("image/jpeg".to_string(), "C".repeat(120)),
    ];
    let mut non_obj_val = json!(["raw"]);
    enforce_mcp_image_budget_with_cap(&mut raw_imgs, &mut non_obj_val, 150);
    assert_eq!(raw_imgs.len(), 1);
    assert!(non_obj_val.get("image_budget_warning").is_some());

    // On macOS/Windows, verify real PNG downsampling reduces oversized PNGs under the budget.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let mut rgba = image::RgbaImage::new(600, 600);
        for (x, y, px) in rgba.enumerate_pixels_mut() {
            *px = image::Rgba([
                ((x * 37 + y * 13) % 256) as u8,
                (((x * 17) ^ (y * 29)) % 256) as u8,
                ((x.wrapping_mul(y) + x) % 256) as u8,
                255,
            ]);
        }
        let mut png_bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut png_bytes, image::ImageFormat::Png)
            .unwrap();
        let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes.into_inner());
        assert!(png_b64.len() > 200_000, "test PNG should be large enough");
        let mut png_imgs = vec![("image/png".to_string(), png_b64.clone())];
        let mut val = json!({});
        let small_cap = png_b64.len() / 2;
        enforce_mcp_image_budget_with_cap(&mut png_imgs, &mut val, small_cap);
        assert_eq!(png_imgs.len(), 1);
        assert!(png_imgs[0].1.len() <= small_cap);
        assert_eq!(val["inline_images_summary"]["downsampled"], 1);
    }

    // 3. Nested REPL PDF offload (both single `value` object and array inside `value`).
    let dir = tempdir().unwrap();
    let pdf_b64 = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4\nrepl\n%%EOF");
    let repl_pdf_blocks = format_mcp_tool_content_with_pdf(
        json!({
            "session_id": "s1",
            "value": {
                "mime_type": "application/pdf",
                "data_base64": pdf_b64,
                "byte_length": 20
            }
        }),
        false,
        Some(dir.path().join("nested.pdf").to_str().unwrap()),
        false,
    );
    let repl_pdf_json: Value =
        serde_json::from_str(repl_pdf_blocks[0]["text"].as_str().unwrap()).unwrap();
    assert!(repl_pdf_json["value"].get("data_base64").is_none());
    assert_eq!(
        repl_pdf_json["value"]["saved_to"],
        dir.path().join("nested.pdf").display().to_string()
    );
    assert_eq!(
        std::fs::read(dir.path().join("nested.pdf")).unwrap(),
        b"%PDF-1.4\nrepl\n%%EOF"
    );

    let repl_arr_blocks = format_mcp_tool_content_with_pdf(
        json!({
            "session_id": "s1",
            "value": [{
                "mime_type": "application/pdf",
                "data_base64": pdf_b64,
                "byte_length": 20
            }]
        }),
        false,
        None,
        false,
    );
    let repl_arr_json: Value =
        serde_json::from_str(repl_arr_blocks[0]["text"].as_str().unwrap()).unwrap();
    assert!(repl_arr_json["value"][0].get("data_base64").is_none());
    let temp_saved = repl_arr_json["value"][0]["saved_to"].as_str().unwrap();
    assert!(std::path::Path::new(temp_saved).exists());
    let _ = std::fs::remove_file(temp_saved);

    // 4. Remote REPL kind routing + scope-denial fallback for computer-use-only devices.
    assert_eq!(
        select_preferred_remote_repl_kind("repl", &json!({ "code": "computer.status()" })),
        CommandKind::ComputerUse
    );
    assert_eq!(
        select_preferred_remote_repl_kind("repl", &json!({ "code": "browser.status()" })),
        CommandKind::BrowserUse
    );
    assert_eq!(
        select_preferred_remote_repl_kind(
            "repl",
            &json!({ "code": "computer.status(); browser.status()" })
        ),
        CommandKind::BrowserUse
    );
    assert_eq!(
        select_preferred_remote_repl_kind("repl_docs", &json!({})),
        CommandKind::BrowserUse
    );

    assert!(is_remote_repl_kind_scope_denied(
        "open_call failed with status 403: grant_scope_mismatch"
    ));
    assert!(is_remote_repl_kind_scope_denied(
        "grant scope RemoteQuery / browser_use None does not allow command kind BrowserUse"
    ));
    assert!(is_remote_repl_kind_scope_denied(
        "browser use is disabled on target device"
    ));
    assert!(!is_remote_repl_kind_scope_denied("connection refused"));

    // BrowserUse denied -> retries ComputerUse and succeeds!
    let mut attempts = Vec::new();
    let fb_ok = execute_with_repl_kind_fallback(CommandKind::BrowserUse, |kind| {
        attempts.push(kind);
        async move {
            if kind == CommandKind::BrowserUse {
                Err(BifrostError::Network(
                    "open_call failed with status 403: grant_scope_mismatch".to_string(),
                ))
            } else {
                Ok(json!({ "ok": true, "routed": "computer_use" }))
            }
        }
    })
    .await
    .expect("should fall back to ComputerUse when BrowserUse is denied");
    assert_eq!(
        attempts,
        vec![CommandKind::BrowserUse, CommandKind::ComputerUse]
    );
    assert_eq!(fb_ok["routed"], "computer_use");

    // Non-scope error does NOT retry.
    let mut no_retry_attempts = Vec::new();
    let non_scope_err = execute_with_repl_kind_fallback(CommandKind::BrowserUse, |kind| {
        no_retry_attempts.push(kind);
        async move { Err(BifrostError::Network("connection reset".to_string())) }
    })
    .await
    .expect_err("non-scope error must not retry");
    assert_eq!(no_retry_attempts, vec![CommandKind::BrowserUse]);
    assert!(non_scope_err.contains("connection reset"));

    // 5. MCP `notifications/cancelled` promptly cancels slow in-flight tools/call and runs Drop cleanup!
    assert_eq!(
        extract_cancelled_request_id(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 7, "reason": "user aborted" }
        })),
        Some("v:7".to_string())
    );
    assert_eq!(
        extract_cancelled_request_id(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "req-abc" }
        })),
        Some("s:req-abc".to_string())
    );
    assert!(extract_cancelled_request_id(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    }))
    .is_none());

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct SlowCancelExec {
        started: Arc<tokio::sync::Notify>,
        dropped: Arc<AtomicBool>,
    }

    impl McpExecutor for SlowCancelExec {
        fn execute_computer<'a>(&'a self, _: &'a str, _: &'a Value) -> McpExecFuture<'a> {
            Box::pin(async { Ok(json!({})) })
        }
        fn execute_browser<'a>(&'a self, _: &'a str, _: &'a Value) -> McpExecFuture<'a> {
            Box::pin(async { Ok(json!({})) })
        }
        fn execute_repl<'a>(&'a self, _: &'a Value) -> McpExecFuture<'a> {
            let started = Arc::clone(&self.started);
            let dropped = Arc::clone(&self.dropped);
            Box::pin(async move {
                let _guard = DropFlag(dropped);
                started.notify_one();
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(json!({ "never": true }))
            })
        }
        fn execute_repl_docs<'a>(&'a self, _: &'a Value) -> McpExecFuture<'a> {
            Box::pin(async { Ok(json!({})) })
        }
    }

    let started = Arc::new(tokio::sync::Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let exec = SlowCancelExec {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
    };

    let (mut client_w, server_r) = tokio::io::duplex(4096);
    let mut server_out = Vec::<u8>::new();
    let started_wait = Arc::clone(&started);
    let writer_task = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        client_w
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"automation_repl\",\"arguments\":{\"code\":\"sleep(30000)\"}}}\n",
            )
            .await
            .unwrap();
        client_w.flush().await.unwrap();
        started_wait.notified().await;
        client_w
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\",\"params\":{\"requestId\":7,\"reason\":\"abort\"}}\n",
            )
            .await
            .unwrap();
        client_w
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        client_w.flush().await.unwrap();
        drop(client_w);
    });

    let t0 = Instant::now();
    run_mcp_async_io_loop(
        tokio::io::BufReader::new(server_r),
        &mut server_out,
        &exec,
        None,
        "full",
    )
    .await
    .unwrap();
    writer_task.await.unwrap();

    assert!(
        t0.elapsed() < Duration::from_secs(3),
        "notifications/cancelled must cancel 30s call promptly"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "cancelled tool future must be dropped for cleanup"
    );
    let out_lines: Vec<Value> = String::from_utf8(server_out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        out_lines.len(),
        1,
        "cancelled request must emit no response"
    );
    assert_eq!(out_lines[0]["id"], 8);
}

#[test]
fn batch_tool_schemas_document_required_command_field() {
    let tools = mcp_tools_schema();
    let arr = tools.as_array().unwrap();
    for tool_name in ["browser_batch", "computer_batch"] {
        let tool = arr
            .iter()
            .find(|t| t["name"] == tool_name)
            .unwrap_or_else(|| panic!("missing tool {tool_name}"));
        let items = &tool["inputSchema"]["properties"]["steps"]["items"];
        assert_eq!(items["type"], "object");
        assert_eq!(items["required"], json!(["command"]));
        assert_eq!(items["properties"]["command"]["type"], "string");
        assert_eq!(items["properties"]["args"]["type"], "object");
    }
}

#[test]
fn prepare_remote_browser_args_strips_print_pdf_output_only() {
    let pdf_path = std::env::temp_dir().join("local.pdf").display().to_string();
    let pdf_args = json!({ "output": pdf_path, "landscape": true });
    let stripped = prepare_remote_browser_args("print_pdf", &pdf_args);
    assert!(stripped.get("output").is_none());
    assert_eq!(stripped["landscape"], true);

    let png_path = std::env::temp_dir().join("keep.png").display().to_string();
    let other = json!({ "output": png_path });
    assert_eq!(prepare_remote_browser_args("screenshot", &other), other);

    let tools = mcp_tools_schema();
    let launch = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "browser_launch")
        .unwrap();
    assert_eq!(
        launch["inputSchema"]["properties"]["proxy_port"]["type"],
        "integer"
    );
    assert_eq!(
        launch["inputSchema"]["properties"]["isolated_profile"]["type"],
        "boolean"
    );
    assert_eq!(
        launch["inputSchema"]["properties"]["profile_dir"]["type"],
        "string"
    );
    assert_eq!(
        launch["inputSchema"]["properties"]["profile_directory"]["type"],
        "string"
    );
}

#[test]
fn mcp_schemas_expose_browser_dispatch_key_events_and_screenshot_scaling_and_crop_fields() {
    let tools = mcp_tools_schema();
    let find = |name: &str| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("missing MCP tool {name}"))
    };

    let b_type = find("browser_type_text");
    assert_eq!(
        b_type["inputSchema"]["properties"]["dispatch_key_events"]["type"],
        "boolean"
    );

    let b_shot = find("browser_screenshot");
    assert_eq!(
        b_shot["inputSchema"]["properties"]["max_width"]["type"],
        "integer"
    );
    assert!(b_shot["inputSchema"]["properties"]["region"]["anyOf"].is_array());
    assert_eq!(
        b_shot["inputSchema"]["properties"]["clip"]["type"],
        "object"
    );
    assert_eq!(
        b_shot["inputSchema"]["properties"]["clip"]["properties"]["scale"]["type"],
        "number"
    );

    let c_shot = find("computer_screenshot");
    assert_eq!(
        c_shot["inputSchema"]["properties"]["max_width"]["type"],
        "integer"
    );
    assert!(c_shot["inputSchema"]["properties"]["region"]["anyOf"].is_array());
    assert_eq!(
        c_shot["inputSchema"]["properties"]["format"]["type"],
        "string"
    );
}

#[tokio::test]
async fn mcp_schema_hygiene_defaults_session_binding_and_remote_device_tools() {
    // 1. Default mode is lean `repl` (8 tools)
    let default_args = RemoteMcpArgs::default();
    assert_eq!(default_args.mode, "repl");

    let repl_tools = mcp_tools_schema_for_mode("repl");
    let repl_arr = repl_tools.as_array().unwrap();
    assert_eq!(repl_arr.len(), 8);

    // Every property of `automation_repl` has a non-empty description
    let repl_tool = repl_arr
        .iter()
        .find(|t| t["name"] == "automation_repl")
        .unwrap();
    for (prop_name, prop_schema) in repl_tool["inputSchema"]["properties"].as_object().unwrap() {
        assert!(
            prop_schema
                .get("description")
                .and_then(Value::as_str)
                .is_some_and(|d| !d.is_empty()),
            "automation_repl.{prop_name} missing description"
        );
    }

    // 2. Full schema hygiene checks: no duplicate `target` property, fixed computer_batch, computer_scroll, browser coordinate_space, enums
    let full_tools = mcp_tools_schema_for_mode("full");
    let full_arr = full_tools.as_array().unwrap();
    let find_tool = |name: &str| full_arr.iter().find(|t| t["name"] == name).unwrap();
    for t in full_arr {
        let props = t["inputSchema"]["properties"].as_object().unwrap();
        assert!(
            !props.contains_key("target"),
            "tool {} should not advertise duplicate 'target' alias",
            t["name"]
        );
    }

    let comp_batch_desc = find_tool("computer_batch")["inputSchema"]["properties"]["steps"]
        ["description"]
        .as_str()
        .unwrap();
    assert!(comp_batch_desc.contains("activate"));
    assert!(!comp_batch_desc.contains("navigate"));

    let comp_scroll_props = &find_tool("computer_scroll")["inputSchema"]["properties"];
    assert!(comp_scroll_props.get("app").is_some());
    assert!(comp_scroll_props.get("coordinate_space").is_some());
    assert!(comp_scroll_props.get("snapshot_id").is_some());

    assert_eq!(
        find_tool("computer_screenshot")["inputSchema"]["properties"]["format"]["enum"],
        json!(["jpeg", "png"])
    );
    assert_eq!(
        find_tool("browser_select_text")["inputSchema"]["properties"]["selection_type"]["enum"],
        json!(["select", "cursor_before", "cursor_after"])
    );
    assert_eq!(
        find_tool("browser_console")["inputSchema"]["properties"]["level"]["enum"],
        json!(["error", "warn", "info", "log", "debug"])
    );
    for btool in [
        "browser_click",
        "browser_hover",
        "browser_drag",
        "browser_scroll",
    ] {
        let props = &find_tool(btool)["inputSchema"]["properties"];
        assert_eq!(
            props["coordinate_space"]["enum"],
            json!(["viewport", "document", "image"]),
            "{btool} missing coordinate_space enum"
        );
        assert!(
            props.get("screenshot_id").is_some(),
            "{btool} missing screenshot_id"
        );
        assert!(
            props.get("snapshot_id").is_some(),
            "{btool} missing snapshot_id"
        );
    }
    assert!(find_tool("computer_state")["inputSchema"]["properties"]
        .get("interactive_only")
        .is_some());
    assert!(find_tool("browser_state")["inputSchema"]["properties"]
        .get("interactive_only")
        .is_some());

    // 3. Silent backward compatibility for `target` alias in extract_device_override
    let mut legacy_args = json!({ "target": "mac-mini", "code": "1+1" });
    assert_eq!(
        extract_device_override(&mut legacy_args).as_deref(),
        Some("mac-mini")
    );
    assert!(legacy_args.get("target").is_none());

    // 4. Session-level device binding in UnifiedMcpExecutor
    let dir = tempfile::tempdir().unwrap();
    let unified = UnifiedMcpExecutor::new(
        AutomationManager::new(dir.path().to_path_buf(), None),
        None,
        "https://relay.example.test".to_string(),
    );
    assert_eq!(
        unified
            .resolve_repl_device_selector(Some("mac-studio"), &json!({ "session_id": "s1" }))
            .as_deref(),
        Some("mac-studio")
    );
    // Omitting `device` reuses bound device for `s1`
    assert_eq!(
        unified
            .resolve_repl_device_selector(None, &json!({ "session_id": "s1" }))
            .as_deref(),
        Some("mac-studio")
    );
    // Different session stays unbound
    assert_eq!(
        unified.resolve_repl_device_selector(None, &json!({ "session_id": "s2" })),
        None
    );
    // Explicit override to local updates binding
    assert_eq!(
        unified
            .resolve_repl_device_selector(Some("local"), &json!({ "session_id": "s1" }))
            .as_deref(),
        Some("local")
    );
    assert_eq!(
        unified
            .resolve_repl_device_selector(None, &json!({ "session_id": "s1" }))
            .as_deref(),
        Some("local")
    );
    // Closing clears binding
    assert_eq!(
        unified
            .resolve_repl_device_selector(None, &json!({ "session_id": "s1", "close": true }))
            .as_deref(),
        Some("local")
    );
    assert_eq!(
        unified.resolve_repl_device_selector(None, &json!({ "session_id": "s1" })),
        None
    );

    // 5. list_devices exposes local scopes; remote_file/remote_exec reject local target with actionable guidance
    let dev_list = handle_mcp_request_with_mode(
        &json!({ "jsonrpc": "2.0", "id": 100, "method": "tools/call", "params": { "name": "list_devices", "arguments": { "probe_remote": false } } }),
        &unified,
        None,
        "repl",
    )
    .await
    .unwrap();
    let dev_val: Value =
        serde_json::from_str(dev_list["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(dev_val["local"]["scopes"]["computer_use"].is_string());
    assert!(dev_val["local"]["scopes"]["browser_use"].is_string());

    for tool_name in ["remote_file", "remote_exec"] {
        let resp = handle_mcp_request_with_mode(
            &json!({ "jsonrpc": "2.0", "id": 101, "method": "tools/call", "params": { "name": tool_name, "arguments": { "device": "local", "action": "list" } } }),
            &unified,
            None,
            "repl",
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        let msg = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            msg.contains("Next step: Call `list_devices`"),
            "{tool_name}: {msg}"
        );
    }

    // remote_job list succeeds without a remote target
    let job_resp = handle_mcp_request_with_mode(
        &json!({ "jsonrpc": "2.0", "id": 102, "method": "tools/call", "params": { "name": "remote_job", "arguments": { "action": "list" } } }),
        &unified,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(job_resp["result"]["isError"], false);
    let job_val: Value =
        serde_json::from_str(job_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(job_val["jobs"].is_array());

    // Cover default McpExecutor trait methods & UnifiedMcpExecutor remote error forwarding
    let local_only = LocalMcpExecutor(AutomationManager::new(dir.path().to_path_buf(), None));
    assert!(local_only
        .execute_remote_file_on(None, &json!({}))
        .await
        .is_err());
    assert!(local_only
        .execute_remote_exec_on(None, &json!({}))
        .await
        .is_err());
    assert!(local_only
        .execute_remote_job_on(None, &json!({}))
        .await
        .is_err());

    let bad_unified = UnifiedMcpExecutor::new(
        AutomationManager::new(dir.path().to_path_buf(), None),
        None,
        "://invalid-relay".to_string(),
    );
    assert!(bad_unified
        .execute_remote_file_on(Some("missing-dev"), &json!({ "action": "list" }))
        .await
        .is_err());
    assert!(bad_unified
        .execute_remote_exec_on(Some("missing-dev"), &json!({ "program": "pwd" }))
        .await
        .is_err());
}

#[test]
fn lean_mcp_schema_has_complete_descriptions_and_extended_remote_actions() {
    let tools = mcp_tools_schema_for_mode("repl");
    let arr = tools.as_array().expect("tools array");
    assert_eq!(arr.len(), 8);
    for tool in arr {
        let name = tool["name"].as_str().unwrap();
        let props = tool["inputSchema"]["properties"].as_object().unwrap();
        assert!(
            !props.contains_key("target"),
            "{name} should not expose duplicate target"
        );
        for (prop_name, prop_schema) in props {
            let desc = prop_schema["description"].as_str().unwrap_or("");
            assert!(
                !desc.is_empty(),
                "default MCP tool {name}.{prop_name} must have a non-empty description"
            );
        }
    }
    let rf = arr.iter().find(|t| t["name"] == "remote_file").unwrap();
    let rf_actions: Vec<&str> = rf["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(rf_actions.contains(&"scratch-dir"));
    assert!(rf["inputSchema"]["properties"]
        .get("allow_overwrite")
        .is_some());

    let rj = arr.iter().find(|t| t["name"] == "remote_job").unwrap();
    let rj_actions: Vec<&str> = rj["inputSchema"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(rj_actions, vec!["list", "status", "logs", "watch"]);

    let full = mcp_tools_schema_for_mode("full");
    let full_arr = full.as_array().unwrap();
    let bdrag = full_arr
        .iter()
        .find(|t| t["name"] == "browser_drag")
        .unwrap();
    assert!(!bdrag["inputSchema"]["properties"]["steps"]["description"]
        .as_str()
        .unwrap_or("")
        .is_empty());

    let repl_tool = arr.iter().find(|t| t["name"] == "automation_repl").unwrap();
    let repl_desc = repl_tool["description"].as_str().unwrap_or("");
    assert!(repl_desc.contains("browser.tabs()"));
    assert!(repl_desc.contains("browser.state()"));
    assert!(repl_desc.contains("screen is locked"));

    let bstatus_tool = arr.iter().find(|t| t["name"] == "browser_status").unwrap();
    let bstatus_desc = bstatus_tool["description"].as_str().unwrap_or("");
    assert!(bstatus_desc.contains("setup_guidance"));
    assert!(bstatus_desc.contains("screen is locked"));
}

#[tokio::test]
async fn mcp_list_devices_browser_status_and_error_guidance_surface_dual_plugin_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = bifrost_automation::config::AutomationConfig::default();
    cfg.browser_use.managed_cdp_port = 1; // guaranteed unreachable loopback port
    cfg.browser_use.auto_enable_codex_compat = false;
    cfg.save(dir.path()).unwrap();

    let executor = LocalMcpExecutor(AutomationManager::new(dir.path().to_path_buf(), None));

    // list_devices exposes structured recommended_actions & next_steps when browser is disconnected.
    let list_resp = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 101,
            "method": "tools/call",
            "params": { "name": "list_devices", "arguments": { "probe_remote": false } }
        }),
        &executor,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(list_resp["result"]["isError"], false);
    let list_val: Value =
        serde_json::from_str(list_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(list_val["local"]["browser_connected"], false);
    assert!(list_val["local"]["recommended_actions"]
        .as_array()
        .is_some_and(|a| !a.is_empty()));
    assert!(list_val["local"]["next_steps"]
        .as_array()
        .is_some_and(|a| !a.is_empty()));

    // browser_status returns structured dual-plugin recovery guidance.
    let bs_resp = handle_mcp_request_with_mode(
        &json!({
            "jsonrpc": "2.0",
            "id": 102,
            "method": "tools/call",
            "params": { "name": "browser_status", "arguments": {} }
        }),
        &executor,
        None,
        "repl",
    )
    .await
    .unwrap();
    assert_eq!(bs_resp["result"]["isError"], false);
    let bs_val: Value =
        serde_json::from_str(bs_resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(bs_val["connected"], false);
    assert!(bs_val["recommended_actions"]
        .as_array()
        .is_some_and(|a| !a.is_empty()));
    assert!(bs_val["next_steps"]
        .as_array()
        .is_some_and(|a| !a.is_empty()));

    // enrich_mcp_error_guidance fallback mentions both plugin options and direct CDP fallback.
    let legacy = enrich_mcp_error_guidance(
        "browser_tabs",
        "extension bridge unreachable (127.0.0.1:9)".to_string(),
    );
    assert!(legacy.contains("bifrost remote setup --install-extension"));
    assert!(legacy.contains("bifrost remote setup --enable-codex-compat"));
    assert!(legacy.contains("bifrost browser launch"));
    assert!(legacy.contains("--remote-debugging-port=9222"));

    // tools/list browser_status description documents auto-recovery and structured guidance.
    let tools = mcp_tools_schema_for_mode("repl");
    let bs_schema = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "browser_status")
        .unwrap();
    let desc = bs_schema["description"].as_str().unwrap();
    assert!(desc.contains("recommended_actions"));
    assert!(desc.contains("next_steps"));
}
