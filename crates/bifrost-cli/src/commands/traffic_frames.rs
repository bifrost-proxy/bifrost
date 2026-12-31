use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use bifrost_core::{expand_rule_references, RequestContext, RuleParser, RulesResolver};
use serde_json::{json, Value};

use crate::cli::{DevtoolsFormat, RuleShareEnvCommands};

use super::agent_cli_http::{
    effective_format, print_cli_error, print_json_value, AdminJsonClient, AgentCliError,
    AgentCliResult, EXIT_OK,
};

#[derive(Debug, Clone)]
pub struct TrafficFramesOptions {
    pub port: u16,
    pub id: String,
    pub frame_id: Option<u64>,
    pub after: Option<u64>,
    pub limit: usize,
    pub direction: Option<String>,
    pub opcode: Option<String>,
    pub max_bytes: usize,
    pub format: DevtoolsFormat,
}

pub fn handle_traffic_frames(opts: TrafficFramesOptions) -> i32 {
    let client = AdminJsonClient::new(opts.port, Duration::from_secs(15));
    execute_traffic_frames(&client, &opts)
}

pub fn execute_traffic_frames(client: &AdminJsonClient, opts: &TrafficFramesOptions) -> i32 {
    match run_traffic_frames(client, opts) {
        Ok(code) => code,
        Err(err) => {
            print_cli_error(&err, opts.format);
            err.exit_code
        }
    }
}

fn run_traffic_frames(
    client: &AdminJsonClient,
    opts: &TrafficFramesOptions,
) -> AgentCliResult<i32> {
    let enc_id = urlencoding::encode(&opts.id);
    if let Some(fid) = opts.frame_id {
        let mut detail = client.get_json(&format!("/traffic/{enc_id}/frames/{fid}"))?;
        truncate_frame_payload(&mut detail, opts.max_bytes);
        let payload = json!({ "ok": true, "traffic_id": opts.id, "frame": detail });
        match opts.format {
            DevtoolsFormat::Text => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&detail).unwrap_or_else(|_| detail.to_string())
                );
            }
            _ => print_json_value(&payload, opts.format),
        }
        return Ok(EXIT_OK);
    }

    let mut path = format!("/traffic/{enc_id}/frames?limit={}", opts.limit);
    if let Some(after) = opts.after {
        path.push_str(&format!("&after={after}"));
    }
    let res = client.get_json(&path)?;
    let frames: Vec<Value> = res["frames"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|f| {
            if let Some(dir) = &opts.direction {
                if !f["direction"]
                    .as_str()
                    .unwrap_or("")
                    .eq_ignore_ascii_case(dir)
                {
                    return false;
                }
            }
            if let Some(op) = &opts.opcode {
                let ft = f["frame_type"]
                    .as_str()
                    .or_else(|| f["opcode"].as_str())
                    .unwrap_or("");
                if !ft.eq_ignore_ascii_case(op) {
                    return false;
                }
            }
            true
        })
        .map(|mut f| {
            truncate_frame_payload(&mut f, opts.max_bytes);
            f
        })
        .collect();

    let payload = json!({
        "ok": true,
        "traffic_id": opts.id,
        "total": frames.len(),
        "last_frame_id": res["last_frame_id"],
        "has_more": res["has_more"],
        "socket_status": res["socket_status"],
        "frames": frames,
    });

    match opts.format {
        DevtoolsFormat::Text => {
            if frames.is_empty() {
                println!("No frames found for traffic '{}'.", opts.id);
            } else {
                for f in &frames {
                    let fid = f["frame_id"].as_u64().unwrap_or(0);
                    let dir = f["direction"].as_str().unwrap_or("-");
                    let kind = f["frame_type"].as_str().unwrap_or("-");
                    let size = f["payload_size"].as_u64().unwrap_or(0);
                    let preview = f["payload_preview"]
                        .as_str()
                        .or_else(|| f["full_payload"].as_str())
                        .unwrap_or("");
                    println!("#{fid:<5} {:7} {:8} {:>6}B  {}", dir, kind, size, preview);
                }
                if res["has_more"].as_bool().unwrap_or(false) {
                    println!(
                        "... more frames available (pass --after {})",
                        res["last_frame_id"].as_u64().unwrap_or(0)
                    );
                }
            }
        }
        DevtoolsFormat::Ndjson => {
            for f in frames {
                print_json_value(&f, DevtoolsFormat::Ndjson);
            }
        }
        _ => print_json_value(&payload, opts.format),
    }
    Ok(EXIT_OK)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> Option<String> {
    if s.len() <= max_bytes {
        return None;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut sliced = s[..end].to_string();
    sliced.push_str("...");
    Some(sliced)
}

fn truncate_frame_payload(frame: &mut Value, max_bytes: usize) -> bool {
    let mut did_truncate = false;
    if let Some(obj) = frame.as_object_mut() {
        for field in [
            "payload_preview",
            "raw_payload_preview",
            "full_payload",
            "raw_full_payload",
            "payload",
        ] {
            if let Some(s) = obj.get(field).and_then(Value::as_str) {
                if let Some(sliced) = truncate_utf8_bytes(s, max_bytes) {
                    obj.insert(field.to_string(), json!(sliced));
                    did_truncate = true;
                }
            }
        }
        if let Some(nested) = obj.get_mut("frame") {
            if truncate_frame_payload(nested, max_bytes) {
                did_truncate = true;
            }
        }
        if did_truncate {
            obj.insert("truncated".to_string(), json!(true));
        }
    }
    did_truncate
}

pub fn handle_rule_validate(
    port: u16,
    content: Option<String>,
    file: Option<&Path>,
    name: Option<String>,
    json_flag: bool,
) -> i32 {
    let client = AdminJsonClient::new(port, Duration::from_secs(15));
    execute_rule_validate(&client, content, file, name, json_flag)
}

pub fn execute_rule_validate(
    client: &AdminJsonClient,
    content: Option<String>,
    file: Option<&Path>,
    name: Option<String>,
    json_flag: bool,
) -> i32 {
    let format = effective_format(DevtoolsFormat::Text, json_flag);
    let res: AgentCliResult<Value> = (|| {
        let rule_text = if let Some(c) = content {
            c
        } else if let Some(f) = file {
            std::fs::read_to_string(f).map_err(|e| {
                AgentCliError::new("IO_ERROR", format!("failed reading '{}': {e}", f.display()))
            })?
        } else if let Some(n) = &name {
            let detail = client.get_json(&format!("/rules/{}", urlencoding::encode(n)))?;
            detail["content"].as_str().unwrap_or_default().to_string()
        } else {
            return Err(AgentCliError::usage(
                "provide --content, --file, or --name to validate",
            ));
        };
        client.post_json(
            "/rules/validate",
            &json!({ "content": rule_text, "current_rule_name": name }),
        )
    })();

    match res {
        Ok(val) => {
            let valid = val["valid"].as_bool().unwrap_or(true);
            match format {
                DevtoolsFormat::Text => {
                    println!("Valid: {valid}");
                    for e in val["errors"].as_array().into_iter().flatten() {
                        println!("  error: {e}");
                    }
                    for w in val["warnings"].as_array().into_iter().flatten() {
                        println!("  warning: {w}");
                    }
                }
                _ => print_json_value(&json!({ "ok": valid, "validation": val }), format),
            }
            if valid {
                EXIT_OK
            } else {
                1
            }
        }
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

pub fn handle_rule_test(port: u16, target_url: &str, method_str: &str, json_flag: bool) -> i32 {
    let client = AdminJsonClient::new(port, Duration::from_secs(15));
    execute_rule_test(&client, target_url, method_str, json_flag)
}

pub fn execute_rule_test(
    client: &AdminJsonClient,
    target_url: &str,
    method_str: &str,
    json_flag: bool,
) -> i32 {
    let format = effective_format(DevtoolsFormat::Text, json_flag);
    let res = compute_rule_test_result(client, target_url, method_str);
    match res {
        Ok(val) => {
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Rule Test: {} {} ({} matched)",
                        val["method"].as_str().unwrap_or("GET"),
                        target_url,
                        val["matched_count"].as_u64().unwrap_or(0)
                    );
                    for m in val["matched_rules"].as_array().into_iter().flatten() {
                        println!(
                            "  {} -> {:?}://{}",
                            m["pattern"].as_str().unwrap_or("-"),
                            m["protocol"].as_str().unwrap_or("-"),
                            m["value"].as_str().unwrap_or("")
                        );
                    }
                }
                _ => print_json_value(&val, format),
            }
            EXIT_OK
        }
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn compute_rule_test_result(
    client: &AdminJsonClient,
    target_url: &str,
    method_str: &str,
) -> AgentCliResult<Value> {
    let list_val = client.get_json("/rules")?;
    let items = list_val
        .as_array()
        .or_else(|| list_val.get("rules").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default();

    let mut reference_catalog: HashMap<String, String> = HashMap::new();
    let mut enabled_entries: Vec<(String, String)> = Vec::new();
    let mut enabled_files = Vec::new();
    for item in items {
        let Some(name) = item["name"].as_str() else {
            continue;
        };
        let enabled = item["enabled"].as_bool().unwrap_or(false);
        if let Ok(detail) = client.get_json(&format!("/rules/{}", urlencoding::encode(name))) {
            let content = detail["content"].as_str().unwrap_or_default().to_string();
            reference_catalog.insert(name.to_string(), content.clone());
            if enabled {
                enabled_files.push(name.to_string());
                enabled_entries.push((name.to_string(), content));
            }
        } else if enabled {
            enabled_files.push(name.to_string());
        }
    }
    let mut all_rules = Vec::new();
    let mut reference_warnings = Vec::new();
    let parser = RuleParser::new();
    for (name, content) in enabled_entries {
        let expanded = match expand_rule_references(&name, &content, &reference_catalog) {
            Ok(text) => text,
            Err(err) => {
                reference_warnings.push(format!("{name}: {err}"));
                content
            }
        };
        let parsed = parser.parse_rules_tolerant(&expanded);
        all_rules.extend(parsed.rules);
    }
    let resolver = RulesResolver::new(all_rules);
    let mut ctx = RequestContext::from_url(target_url);
    ctx.method = method_str.to_ascii_uppercase();
    let resolved = resolver.resolve(&ctx);
    let matched: Vec<Value> = resolved
        .rules
        .iter()
        .map(|r| {
            json!({
                "pattern": r.rule.pattern,
                "protocol": format!("{:?}", r.rule.protocol),
                "value": r.rule.value,
                "raw": r.rule.raw,
                "line": r.rule.line,
            })
        })
        .collect();
    let mut result = json!({
        "ok": true,
        "url": target_url,
        "method": ctx.method,
        "enabled_rule_files": enabled_files,
        "matched_count": matched.len(),
        "matched_rules": matched,
    });
    if !reference_warnings.is_empty() {
        result["warnings"] = json!(reference_warnings);
    }
    Ok(result)
}

pub fn handle_rule_share_env(port: u16, action: RuleShareEnvCommands) -> i32 {
    let client = AdminJsonClient::new(port, Duration::from_secs(15));
    execute_rule_share_env(&client, action)
}

pub fn execute_rule_share_env(client: &AdminJsonClient, action: RuleShareEnvCommands) -> i32 {
    let (res, json_flag) = match action {
        RuleShareEnvCommands::Status { json } => (client.get_json("/rules/share-env/status"), json),
        RuleShareEnvCommands::Exit { json } => (client.post_empty("/rules/share-env/exit"), json),
    };
    let format = effective_format(DevtoolsFormat::Text, json_flag);
    match res {
        Ok(val) => {
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "share_env": val }), format),
            }
            EXIT_OK
        }
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

pub fn handle_script_test_via_api(
    port: u16,
    script_type: &str,
    script_name: &str,
    traffic_id: Option<&str>,
    input_file: Option<&Path>,
    json_flag: bool,
) -> i32 {
    let client = AdminJsonClient::new(port, Duration::from_secs(20));
    execute_script_test_via_api(
        &client,
        script_type,
        script_name,
        traffic_id,
        input_file,
        json_flag,
    )
}

pub fn execute_script_test_via_api(
    client: &AdminJsonClient,
    script_type: &str,
    script_name: &str,
    traffic_id: Option<&str>,
    input_file: Option<&Path>,
    json_flag: bool,
) -> i32 {
    let format = effective_format(DevtoolsFormat::Text, json_flag);
    let res: AgentCliResult<Value> = (|| {
        let script_detail = client.get_json(&format!(
            "/scripts/{}/{}",
            urlencoding::encode(script_type),
            urlencoding::encode(script_name)
        ))?;
        let content = script_detail["content"]
            .as_str()
            .unwrap_or_default()
            .to_string();

        let (mock_request, mock_response) = if let Some(path) = input_file {
            let text = std::fs::read_to_string(path).map_err(|e| {
                AgentCliError::new(
                    "IO_ERROR",
                    format!("failed reading '{}': {e}", path.display()),
                )
            })?;
            let v: Value = serde_json::from_str(&text)
                .map_err(|e| AgentCliError::usage(format!("invalid input JSON: {e}")))?;
            (
                v.get("mock_request")
                    .cloned()
                    .or_else(|| v.get("request").cloned()),
                v.get("mock_response")
                    .cloned()
                    .or_else(|| v.get("response").cloned()),
            )
        } else if let Some(tid) = traffic_id {
            let enc = urlencoding::encode(tid);
            let tr = client.get_json(&format!("/traffic/{enc}"))?;
            let req_body = client
                .get_json(&format!("/traffic/{enc}/request-body"))
                .ok()
                .and_then(|v| v["data"].as_str().map(str::to_string));
            let res_body = client
                .get_json(&format!("/traffic/{enc}/response-body"))
                .ok()
                .and_then(|v| v["data"].as_str().map(str::to_string));
            let req_headers = pairs_to_map(&tr["request_headers"]);
            let res_headers = pairs_to_map(&tr["response_headers"]);
            let mock_req = json!({
                "url": tr["url"].as_str().unwrap_or("https://example.com/"),
                "method": tr["method"].as_str().unwrap_or("GET"),
                "headers": req_headers,
                "body": req_body,
            });
            let mock_res = json!({
                "status": tr["status"].as_u64().unwrap_or(200),
                "headers": res_headers,
                "body": res_body,
            });
            (Some(mock_req), Some(mock_res))
        } else {
            (None, None)
        };

        let mut payload = serde_json::Map::new();
        payload.insert("type".to_string(), json!(script_type));
        payload.insert("content".to_string(), json!(content));
        if let Some(mr) = mock_request {
            payload.insert("mock_request".to_string(), mr);
        }
        if let Some(ms) = mock_response {
            payload.insert("mock_response".to_string(), ms);
        }
        client.post_json("/scripts/test", &Value::Object(payload))
    })();

    match res {
        Ok(val) => {
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "result": val }), format),
            }
            EXIT_OK
        }
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn pairs_to_map(val: &Value) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(pair) = item.as_array() {
                if let (Some(k), Some(v)) = (
                    pair.first().and_then(Value::as_str),
                    pair.get(1).and_then(Value::as_str),
                ) {
                    map.insert(k.to_string(), v.to_string());
                }
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agent_cli_http::EXIT_USAGE;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn traffic_frames_rule_validate_test_share_env_and_script_test_wiremock() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/traffic/tr-ws/frames"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "frames": [
                        {"frame_id": 1, "direction": "send", "frame_type": "text", "payload_size": 5, "payload_preview": "hello"},
                        {"frame_id": 2, "direction": "receive", "frame_type": "sse", "payload_size": 20, "payload_preview": "0123456789abcdefghij"}
                    ],
                    "last_frame_id": 2,
                    "has_more": true,
                    "socket_status": {"is_open": true}
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/traffic/tr-ws/frames/2"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "frame_id": 2, "direction": "receive", "frame_type": "sse", "full_payload": "data: hi"
                })))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/rules/validate"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "valid": true, "errors": [], "warnings": ["unused var"]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                    {"name": "dev", "enabled": true},
                    {"name": "off", "enabled": false}
                ])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules/dev"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "name": "dev", "enabled": true, "content": "*.api.test http://127.0.0.1:8080\n"
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules/share-env/status"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"active": false})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/rules/share-env/exit"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"exited": true})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/scripts/request/auth"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "content": "request.headers['x-demo'] = '1';"
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/traffic/tr-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "url": "https://api.test/v1", "method": "POST", "status": 200,
                    "request_headers": [["X-In", "a"]], "response_headers": [["X-Out", "b"]]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/traffic/tr-1/request-body"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": "{}"})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/traffic/tr-1/response-body"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": "{\"ok\":true}"})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/scripts/test"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"success": true})))
                .mount(&server)
                .await;
            server
        });

        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));
        for fmt in [
            DevtoolsFormat::Text,
            DevtoolsFormat::Json,
            DevtoolsFormat::Ndjson,
        ] {
            assert_eq!(
                execute_traffic_frames(
                    &client,
                    &TrafficFramesOptions {
                        port: 0,
                        id: "tr-ws".into(),
                        frame_id: None,
                        after: Some(0),
                        limit: 50,
                        direction: Some("receive".into()),
                        opcode: Some("sse".into()),
                        max_bytes: 8,
                        format: fmt,
                    }
                ),
                EXIT_OK
            );
        }
        assert_eq!(
            execute_traffic_frames(
                &client,
                &TrafficFramesOptions {
                    port: 0,
                    id: "tr-ws".into(),
                    frame_id: Some(2),
                    after: None,
                    limit: 50,
                    direction: None,
                    opcode: None,
                    max_bytes: 100,
                    format: DevtoolsFormat::Json,
                }
            ),
            EXIT_OK
        );

        assert_eq!(
            execute_rule_validate(
                &client,
                Some("a.test http://127.0.0.1".into()),
                None,
                None,
                false
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_rule_validate(&client, None, None, Some("dev".into()), true),
            EXIT_OK
        );
        assert_eq!(
            execute_rule_validate(&client, None, None, None, true),
            EXIT_USAGE
        );

        assert_eq!(
            execute_rule_test(&client, "https://v1.api.test/x", "GET", false),
            EXIT_OK
        );
        assert_eq!(
            execute_rule_test(&client, "https://v1.api.test/x", "POST", true),
            EXIT_OK
        );

        assert_eq!(
            execute_rule_share_env(&client, RuleShareEnvCommands::Status { json: true }),
            EXIT_OK
        );
        assert_eq!(
            execute_rule_share_env(&client, RuleShareEnvCommands::Exit { json: false }),
            EXIT_OK
        );

        let tmp = tempfile::tempdir().unwrap();
        let inp = tmp.path().join("mock.json");
        std::fs::write(
            &inp,
            r#"{"mock_request":{"url":"https://a.test","method":"GET","headers":{}}}"#,
        )
        .unwrap();
        assert_eq!(
            execute_script_test_via_api(&client, "request", "auth", Some("tr-1"), None, true),
            EXIT_OK
        );
        assert_eq!(
            execute_script_test_via_api(&client, "request", "auth", None, Some(&inp), false),
            EXIT_OK
        );
    }

    #[test]
    fn truncate_frame_payload_handles_raw_full_and_nested_frame_fields() {
        let mut detail = json!({
            "frame": {
                "frame_id": 2,
                "payload_preview": "abcdefghijkl",
                "raw_payload_preview": "你好世界测试数据"
            },
            "full_payload": "0123456789abcdef",
            "raw_full_payload": "raw-0123456789abcdef"
        });
        assert!(truncate_frame_payload(&mut detail, 8));
        assert_eq!(detail["truncated"], json!(true));
        assert_eq!(detail["full_payload"], json!("01234567..."));
        assert_eq!(detail["raw_full_payload"], json!("raw-0123..."));
        assert_eq!(detail["frame"]["truncated"], json!(true));
        assert_eq!(detail["frame"]["payload_preview"], json!("abcdefgh..."));
        assert_eq!(detail["frame"]["raw_payload_preview"], json!("你好..."));

        let mut short = json!({"full_payload": "ok", "frame": {"payload_preview": "ok"}});
        assert!(!truncate_frame_payload(&mut short, 8));
        assert!(short.get("truncated").is_none());
    }

    #[test]
    fn rule_test_expands_at_ref_to_disabled_rule_file() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                    {"name": "entry", "enabled": true},
                    {"name": "shared", "enabled": false}
                ])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules/entry"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "name": "entry",
                    "enabled": true,
                    "content": "@shared\n"
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules/shared"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "name": "shared",
                    "enabled": false,
                    "content": "*.shared.test http://127.0.0.1:9001\n"
                })))
                .mount(&server)
                .await;
            server
        });
        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));
        let result =
            compute_rule_test_result(&client, "https://api.shared.test/v1", "GET").unwrap();
        assert_eq!(result["matched_count"], json!(1));
        assert_eq!(
            result["matched_rules"][0]["pattern"],
            json!("*.shared.test")
        );
        assert_eq!(result["enabled_rule_files"], json!(["entry"]));
        assert_eq!(
            execute_rule_test(&client, "https://api.shared.test/v1", "GET", true),
            EXIT_OK
        );
    }

    #[test]
    fn rule_test_records_warning_on_cyclic_at_reference() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                    {"name": "cycle_a", "enabled": true},
                    {"name": "cycle_b", "enabled": false},
                    {"name": "missing_detail", "enabled": true}
                ])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules/cycle_a"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "name": "cycle_a",
                    "enabled": true,
                    "content": "@cycle_b\n"
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules/cycle_b"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "name": "cycle_b",
                    "enabled": false,
                    "content": "@cycle_a\n"
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/rules/missing_detail"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            server
        });
        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));
        let res = compute_rule_test_result(&client, "https://example.test/x", "GET").unwrap();
        assert!(res["warnings"].as_array().is_some_and(|w| !w.is_empty()));
    }
}
