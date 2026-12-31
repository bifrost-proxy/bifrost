use std::time::Duration;

use serde_json::{json, Value};

use crate::cli::{
    DevtoolsFormat, ReplayCommands, ReplayGroupCommands, ReplayHistoryCommands, ReplayInvocation,
    ReplayRequestCommands,
};

use super::agent_cli_http::{
    effective_format, parse_duration_ms, parse_header_pair, print_cli_error, print_json_value,
    read_optional_body, AdminJsonClient, AgentCliError, AgentCliResult, EXIT_OK,
};

pub fn handle_replay_command(port: u16, invocation: ReplayInvocation) -> i32 {
    let format = effective_format(invocation.common.format, invocation.common.json);
    let timeout_ms = match parse_duration_ms(&invocation.common.timeout, 600_000) {
        Ok(ms) => ms,
        Err(err) => {
            print_cli_error(&err, format);
            return err.exit_code;
        }
    };
    let client = AdminJsonClient::new(port, Duration::from_millis(timeout_ms));
    execute_replay_command(&client, invocation.action, format, timeout_ms)
}

pub fn execute_replay_command(
    client: &AdminJsonClient,
    action: ReplayCommands,
    format: DevtoolsFormat,
    timeout_ms: u64,
) -> i32 {
    match run_replay(client, action, format, timeout_ms) {
        Ok(code) => code,
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn build_rule_config(rules: &[String], no_rules: bool) -> Value {
    if no_rules {
        json!({ "mode": "none", "selected_rules": [] })
    } else if !rules.is_empty() {
        json!({ "mode": "selected", "selected_rules": rules })
    } else {
        json!({ "mode": "enabled", "selected_rules": [] })
    }
}

fn run_replay(
    client: &AdminJsonClient,
    action: ReplayCommands,
    format: DevtoolsFormat,
    timeout_ms: u64,
) -> AgentCliResult<i32> {
    match action {
        ReplayCommands::Exec {
            method,
            url,
            headers,
            body,
            body_file,
            stdin,
            rules,
            no_rules,
            request_id,
        } => {
            let parsed_headers: Vec<(String, String)> = headers
                .iter()
                .map(|h| parse_header_pair(h))
                .collect::<AgentCliResult<Vec<_>>>()?;
            let resolved_body = read_optional_body(body, body_file.as_deref(), stdin, "body")?;
            let resp = execute_unified_request(
                client,
                &method.to_ascii_uppercase(),
                &url,
                parsed_headers,
                resolved_body,
                request_id,
                build_rule_config(&rules, no_rules),
                timeout_ms,
            )?;
            render_exec_result(&resp, format);
            Ok(EXIT_OK)
        }
        ReplayCommands::ImportCurl {
            curl,
            file,
            stdin,
            save,
            group,
            run,
        } => {
            let raw = read_optional_body(curl, file.as_deref(), stdin, "cURL command")?
                .ok_or_else(|| {
                    AgentCliError::usage("provide cURL command inline, via --file, or via --stdin")
                })?;
            let parsed = parse_curl_command(&raw)?;
            let mut saved_record = Value::Null;
            let mut saved_id = None;
            if let Some(name) = save {
                let kv_headers: Vec<Value> = parsed
                    .headers
                    .iter()
                    .enumerate()
                    .map(|(i, (k, v))| json!({ "id": format!("h{i}"), "key": k, "value": v, "enabled": true }))
                    .collect();
                let replay_body = parsed
                    .body
                    .as_ref()
                    .map(|b| json!({ "type": "raw", "raw_type": "text", "content": b }));
                saved_record = client.post_json(
                    "/replay/requests",
                    &json!({
                        "group_id": group,
                        "name": name,
                        "request_type": "http",
                        "method": parsed.method,
                        "url": parsed.url,
                        "headers": kv_headers,
                        "body": replay_body,
                        "is_saved": true,
                    }),
                )?;
                saved_id = saved_record
                    .get("id")
                    .or_else(|| saved_record.get("data").and_then(|d| d.get("id")))
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            let exec_resp = if run {
                Some(execute_unified_request(
                    client,
                    &parsed.method,
                    &parsed.url,
                    parsed.headers.clone(),
                    parsed.body.clone(),
                    saved_id,
                    build_rule_config(&[], false),
                    timeout_ms,
                )?)
            } else {
                None
            };
            let payload = json!({
                "ok": true,
                "parsed": {
                    "method": parsed.method,
                    "url": parsed.url,
                    "headers": parsed.headers,
                    "body": parsed.body,
                },
                "saved": saved_record,
                "execution": exec_resp,
            });
            match format {
                DevtoolsFormat::Text => {
                    println!("Parsed cURL: {} {}", parsed.method, parsed.url);
                    if !saved_record.is_null() {
                        println!("  Saved request: {}", saved_record);
                    }
                    if let Some(exec) = &payload["execution"].as_object() {
                        println!(
                            "  Executed: status={} duration_ms={}",
                            exec.get("status").unwrap_or(&Value::Null),
                            exec.get("duration_ms").unwrap_or(&Value::Null)
                        );
                    }
                }
                _ => print_json_value(&payload, format),
            }
            Ok(EXIT_OK)
        }
        ReplayCommands::Group { action } => handle_group(client, action, format),
        ReplayCommands::Request { action } => handle_request(client, action, format, timeout_ms),
        ReplayCommands::History { action } => handle_history(client, action, format),
        ReplayCommands::Stats => {
            let stats = client.get_json("/replay/stats")?;
            let payload = json!({ "ok": true, "stats": stats });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&stats).unwrap_or_else(|_| stats.to_string())
                    );
                }
                _ => print_json_value(&payload, format),
            }
            Ok(EXIT_OK)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_unified_request(
    client: &AdminJsonClient,
    method: &str,
    url: &str,
    headers: Vec<(String, String)>,
    body: Option<String>,
    request_id: Option<String>,
    rule_config: Value,
    timeout_ms: u64,
) -> AgentCliResult<Value> {
    let mut payload = serde_json::Map::new();
    payload.insert("method".to_string(), json!(method));
    payload.insert("url".to_string(), json!(url));
    payload.insert("headers".to_string(), json!(headers));
    if let Some(b) = body {
        payload.insert("body".to_string(), json!(b));
    }
    if let Some(rid) = request_id {
        payload.insert("request_id".to_string(), json!(rid));
    }
    payload.insert("rule_config".to_string(), rule_config);
    payload.insert("timeout_ms".to_string(), json!(timeout_ms));
    client.post_json_or_sse(
        "/replay/execute/unified",
        &Value::Object(payload),
        500,
        1024 * 1024,
    )
}

fn render_exec_result(resp: &Value, format: DevtoolsFormat) {
    let data = resp.get("data").unwrap_or(resp);
    let payload = json!({ "ok": true, "result": data });
    match format {
        DevtoolsFormat::Text => {
            if data["streaming"].as_bool().unwrap_or(false) {
                let count = data["event_count"].as_u64().unwrap_or(0);
                let tid = data["traffic_id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                println!(
                    "HTTP {} (SSE stream, {} events) traffic_id={}",
                    data["status"].as_u64().unwrap_or(200),
                    count,
                    tid,
                );
                for ev in data["events"].as_array().into_iter().flatten() {
                    let kind = ev["event"].as_str().unwrap_or("message");
                    println!("  [{kind}] {}", ev["data"]);
                }
                if data["truncated"].as_bool().unwrap_or(false) {
                    println!("... stream truncated at CLI capture limit");
                }
                return;
            }
            println!(
                "HTTP {} ({}ms) traffic_id={}",
                data["status"].as_u64().unwrap_or(0),
                data["duration_ms"].as_u64().unwrap_or(0),
                data["traffic_id"].as_str().unwrap_or("-"),
            );
            if let Some(err) = data["error"].as_str() {
                eprintln!("error: {err}");
            }
            if let Some(body) = data["body"].as_str() {
                if !body.is_empty() {
                    println!("{body}");
                }
            }
        }
        _ => print_json_value(&payload, format),
    }
}

fn serialize_saved_replay_body(body_val: Option<&Value>) -> AgentCliResult<Option<String>> {
    let Some(body_obj) = body_val.and_then(Value::as_object) else {
        return Ok(None);
    };
    let body_type = body_obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("none");
    match body_type {
        "none" => Ok(None),
        "raw" => Ok(body_obj
            .get("content")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)),
        "x-www-form-urlencoded" => {
            let mut ser = url::form_urlencoded::Serializer::new(String::new());
            if let Some(items) = body_obj.get("form_data").and_then(Value::as_array) {
                for item in items {
                    if !item["enabled"].as_bool().unwrap_or(true) {
                        continue;
                    }
                    let key = item["key"].as_str().unwrap_or("");
                    if key.is_empty() {
                        continue;
                    }
                    let value = item["value"].as_str().unwrap_or("");
                    ser.append_pair(key, value);
                }
            }
            let encoded = ser.finish();
            Ok((!encoded.is_empty()).then_some(encoded))
        }
        "form-data" => {
            let mut map = serde_json::Map::new();
            if let Some(items) = body_obj.get("form_data").and_then(Value::as_array) {
                for item in items {
                    if !item["enabled"].as_bool().unwrap_or(true) {
                        continue;
                    }
                    let key = item["key"].as_str().unwrap_or("");
                    if key.is_empty() {
                        continue;
                    }
                    let value = item["value"].as_str().unwrap_or("");
                    map.insert(key.to_string(), json!(value));
                }
            }
            if map.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Value::Object(map).to_string()))
            }
        }
        "binary" => Err(AgentCliError::usage(
            "saved replay request with body type 'binary' is not supported by CLI replay yet",
        )),
        other => Err(AgentCliError::usage(format!(
            "unsupported saved replay body type '{other}'"
        ))),
    }
}

fn handle_group(
    client: &AdminJsonClient,
    action: ReplayGroupCommands,
    format: DevtoolsFormat,
) -> AgentCliResult<i32> {
    match action {
        ReplayGroupCommands::List => {
            let res = client.get_json("/replay/groups")?;
            let groups = res
                .get("groups")
                .or_else(|| res.get("data").and_then(|d| d.get("groups")))
                .and_then(Value::as_array)
                .cloned()
                .or_else(|| res.as_array().cloned())
                .unwrap_or_default();
            let payload = json!({ "ok": true, "total": groups.len(), "groups": groups });
            match format {
                DevtoolsFormat::Text => {
                    if groups.is_empty() {
                        println!("No Replay groups.");
                    } else {
                        for g in &groups {
                            println!(
                                "{}  {}",
                                g["id"].as_str().unwrap_or("-"),
                                g["name"].as_str().unwrap_or("-")
                            );
                        }
                    }
                }
                _ => print_json_value(&payload, format),
            }
        }
        ReplayGroupCommands::Add { name, parent_id } => {
            let res = client.post_json(
                "/replay/groups",
                &json!({ "name": name, "parent_id": parent_id }),
            )?;
            match format {
                DevtoolsFormat::Text => println!("Created Replay group: {res}"),
                _ => print_json_value(&json!({ "ok": true, "group": res }), format),
            }
        }
        ReplayGroupCommands::Rename { id, name } => {
            let enc = urlencoding::encode(&id);
            let res =
                client.put_json(&format!("/replay/groups/{enc}"), &json!({ "name": name }))?;
            match format {
                DevtoolsFormat::Text => println!("Renamed Replay group '{id}' to '{name}'"),
                _ => print_json_value(&json!({ "ok": true, "group": res }), format),
            }
        }
        ReplayGroupCommands::Delete { id } => {
            let enc = urlencoding::encode(&id);
            let res = client.delete_json(&format!("/replay/groups/{enc}"))?;
            match format {
                DevtoolsFormat::Text => println!("Deleted Replay group '{id}'"),
                _ => print_json_value(&json!({ "ok": true, "result": res }), format),
            }
        }
    }
    Ok(EXIT_OK)
}

fn handle_request(
    client: &AdminJsonClient,
    action: ReplayRequestCommands,
    format: DevtoolsFormat,
    timeout_ms: u64,
) -> AgentCliResult<i32> {
    match action {
        ReplayRequestCommands::List { group_id, limit } => {
            let mut path = format!("/replay/requests?limit={limit}");
            if let Some(gid) = group_id {
                path.push_str(&format!("&group_id={}", urlencoding::encode(&gid)));
            }
            let res = client.get_json(&path)?;
            let items = res
                .get("requests")
                .or_else(|| res.get("data").and_then(|d| d.get("requests")))
                .and_then(Value::as_array)
                .cloned()
                .or_else(|| res.as_array().cloned())
                .unwrap_or_default();
            let payload = json!({ "ok": true, "total": items.len(), "requests": items });
            match format {
                DevtoolsFormat::Text => {
                    if items.is_empty() {
                        println!("No saved Replay requests.");
                    } else {
                        for item in &items {
                            println!(
                                "{}  {:6}  {}  {}",
                                item["id"].as_str().unwrap_or("-"),
                                item["method"].as_str().unwrap_or("GET"),
                                item["name"].as_str().unwrap_or("(unnamed)"),
                                item["url"].as_str().unwrap_or("-"),
                            );
                        }
                    }
                }
                _ => print_json_value(&payload, format),
            }
        }
        ReplayRequestCommands::Get { id } => {
            let enc = urlencoding::encode(&id);
            let res = client.get_json(&format!("/replay/requests/{enc}"))?;
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())
                    );
                }
                _ => print_json_value(&json!({ "ok": true, "request": res }), format),
            }
        }
        ReplayRequestCommands::Save {
            name,
            method,
            url,
            headers,
            body,
            body_file,
            group_id,
        } => {
            let kv_headers: Vec<Value> = headers
                .iter()
                .enumerate()
                .map(|(i, h)| {
                    let (k, v) = parse_header_pair(h)?;
                    Ok(json!({ "id": format!("h{i}"), "key": k, "value": v, "enabled": true }))
                })
                .collect::<AgentCliResult<Vec<_>>>()?;
            let resolved_body = read_optional_body(body, body_file.as_deref(), false, "body")?;
            let replay_body =
                resolved_body.map(|b| json!({ "type": "raw", "raw_type": "text", "content": b }));
            let res = client.post_json(
                "/replay/requests",
                &json!({
                    "group_id": group_id,
                    "name": name,
                    "request_type": "http",
                    "method": method.to_ascii_uppercase(),
                    "url": url,
                    "headers": kv_headers,
                    "body": replay_body,
                    "is_saved": true,
                }),
            )?;
            match format {
                DevtoolsFormat::Text => println!("Saved Replay request: {res}"),
                _ => print_json_value(&json!({ "ok": true, "request": res }), format),
            }
        }
        ReplayRequestCommands::Run {
            id,
            rules,
            no_rules,
        } => {
            let enc = urlencoding::encode(&id);
            let saved = client.get_json(&format!("/replay/requests/{enc}"))?;
            let req_obj = saved.get("data").unwrap_or(&saved);
            let method = req_obj["method"].as_str().unwrap_or("GET");
            let url = req_obj["url"]
                .as_str()
                .ok_or_else(|| AgentCliError::new("PARSE_ERROR", "saved request missing url"))?;
            let headers: Vec<(String, String)> = req_obj["headers"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|h| h["enabled"].as_bool().unwrap_or(true))
                        .filter_map(|h| {
                            Some((
                                h["key"].as_str()?.to_string(),
                                h["value"].as_str().unwrap_or_default().to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let body = serialize_saved_replay_body(req_obj.get("body"))?;
            let resp = execute_unified_request(
                client,
                method,
                url,
                headers,
                body,
                Some(id),
                build_rule_config(&rules, no_rules),
                timeout_ms,
            )?;
            render_exec_result(&resp, format);
        }
        ReplayRequestCommands::Delete { id } => {
            let enc = urlencoding::encode(&id);
            let res = client.delete_json(&format!("/replay/requests/{enc}"))?;
            match format {
                DevtoolsFormat::Text => println!("Deleted Replay request '{id}'"),
                _ => print_json_value(&json!({ "ok": true, "result": res }), format),
            }
        }
    }
    Ok(EXIT_OK)
}

fn handle_history(
    client: &AdminJsonClient,
    action: ReplayHistoryCommands,
    format: DevtoolsFormat,
) -> AgentCliResult<i32> {
    match action {
        ReplayHistoryCommands::List { request_id, limit } => {
            let mut path = format!("/replay/history?limit={limit}");
            if let Some(rid) = request_id {
                path.push_str(&format!("&request_id={}", urlencoding::encode(&rid)));
            }
            let res = client.get_json(&path)?;
            let items = res
                .get("history")
                .or_else(|| res.get("data").and_then(|d| d.get("history")))
                .and_then(Value::as_array)
                .cloned()
                .or_else(|| res.as_array().cloned())
                .unwrap_or_default();
            let payload = json!({ "ok": true, "total": items.len(), "history": items });
            match format {
                DevtoolsFormat::Text => {
                    if items.is_empty() {
                        println!("No Replay history entries.");
                    } else {
                        for h in &items {
                            println!(
                                "{}  {:6}  {}  {}ms  {}",
                                h["id"].as_str().unwrap_or("-"),
                                h["method"].as_str().unwrap_or("-"),
                                h["status"].as_u64().unwrap_or(0),
                                h["duration_ms"].as_u64().unwrap_or(0),
                                h["url"].as_str().unwrap_or("-"),
                            );
                        }
                    }
                }
                _ => print_json_value(&payload, format),
            }
        }
        ReplayHistoryCommands::Delete { id } => {
            let enc = urlencoding::encode(&id);
            let res = client.delete_json(&format!("/replay/history/{enc}"))?;
            match format {
                DevtoolsFormat::Text => println!("Deleted Replay history entry '{id}'"),
                _ => print_json_value(&json!({ "ok": true, "result": res }), format),
            }
        }
        ReplayHistoryCommands::Clear { request_id } => {
            let path = match request_id {
                Some(rid) => format!("/replay/history?request_id={}", urlencoding::encode(&rid)),
                None => "/replay/history".to_string(),
            };
            let res = client.delete_json(&path)?;
            match format {
                DevtoolsFormat::Text => println!("Cleared Replay history"),
                _ => print_json_value(&json!({ "ok": true, "result": res }), format),
            }
        }
    }
    Ok(EXIT_OK)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCurl {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}

pub fn parse_curl_command(raw: &str) -> AgentCliResult<ParsedCurl> {
    let normalized = raw.replace("\\\r\n", " ").replace("\\\n", " ");
    let tokens = shell_split(&normalized)?;
    if tokens.is_empty() {
        return Err(AgentCliError::usage("empty cURL command"));
    }
    let mut idx = 0usize;
    if tokens[0].eq_ignore_ascii_case("curl") {
        idx = 1;
    }
    let mut method: Option<String> = None;
    let mut url: Option<String> = None;
    let mut headers = Vec::new();
    let mut data_parts = Vec::new();

    while idx < tokens.len() {
        let tok = &tokens[idx];
        match tok.as_str() {
            "-X" | "--request" => {
                idx += 1;
                if let Some(m) = tokens.get(idx) {
                    method = Some(m.to_ascii_uppercase());
                }
            }
            "-H" | "--header" => {
                idx += 1;
                if let Some(h) = tokens.get(idx) {
                    headers.push(parse_header_pair(h)?);
                }
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-urlencode" => {
                idx += 1;
                if let Some(d) = tokens.get(idx) {
                    data_parts.push(d.clone());
                }
            }
            "--url" => {
                idx += 1;
                if let Some(u) = tokens.get(idx) {
                    url = Some(u.clone());
                }
            }
            "-A" | "--user-agent" => {
                idx += 1;
                if let Some(ua) = tokens.get(idx) {
                    headers.push(("User-Agent".to_string(), ua.clone()));
                }
            }
            "-b" | "--cookie" => {
                idx += 1;
                if let Some(c) = tokens.get(idx) {
                    headers.push(("Cookie".to_string(), c.clone()));
                }
            }
            "-I" | "--head" => {
                method = Some("HEAD".to_string());
            }
            other if !other.starts_with('-') && url.is_none() => {
                url = Some(other.to_string());
            }
            _ => {}
        }
        idx += 1;
    }

    let url = url.ok_or_else(|| AgentCliError::usage("no URL found in cURL command"))?;
    let body = (!data_parts.is_empty()).then(|| data_parts.join("&"));
    let method = method.unwrap_or_else(|| {
        if body.is_some() {
            "POST".to_string()
        } else {
            "GET".to_string()
        }
    });
    Ok(ParsedCurl {
        method,
        url,
        headers,
        body,
    })
}

fn shell_split(input: &str) -> AgentCliResult<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                escaped = true;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            '\\' => {
                escaped = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    out.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            c => {
                cur.push(c);
                has_token = true;
            }
        }
    }
    if in_single || in_double {
        return Err(AgentCliError::usage("unterminated quote in cURL command"));
    }
    if has_token {
        out.push(cur);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use crate::commands::agent_cli_http::EXIT_USAGE;
    use clap::Parser;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn parse_rp(args: &[&str]) -> ReplayInvocation {
        let mut full = vec!["bifrost", "replay"];
        full.extend_from_slice(args);
        let cli = Cli::try_parse_from(full).expect("parse replay args");
        match cli.command {
            Some(Commands::Replay(inv)) => *inv,
            _ => panic!("expected replay command"),
        }
    }

    #[test]
    fn parse_curl_handles_headers_body_quotes_and_errors() {
        let cmd = r#"curl -X PUT 'https://api.test/items/1' \
  -H 'Content-Type: application/json' \
  -A "BifrostAgent/1.0" \
  -b "sid=abc" \
  --data-raw '{"name":"widget"}'"#;
        let parsed = parse_curl_command(cmd).unwrap();
        assert_eq!(parsed.method, "PUT");
        assert_eq!(parsed.url, "https://api.test/items/1");
        assert_eq!(parsed.headers.len(), 3);
        assert_eq!(parsed.body.as_deref(), Some(r#"{"name":"widget"}"#));

        let head = parse_curl_command("curl -I --url https://api.test/health").unwrap();
        assert_eq!(head.method, "HEAD");

        let auto_post = parse_curl_command("curl https://api.test/post -d a=1").unwrap();
        assert_eq!(auto_post.method, "POST");

        assert!(parse_curl_command("").is_err());
        assert!(parse_curl_command("curl -H 'A: 1'").is_err());
        assert!(parse_curl_command("curl 'unterminated").is_err());
    }

    #[test]
    fn replay_cli_full_wiremock_suite() {
        crate::run_with_large_stack(replay_cli_full_wiremock_suite_inner);
    }

    fn replay_cli_full_wiremock_suite_inner() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/replay/execute/unified"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "data": {
                        "traffic_id": "tr-rp-1",
                        "status": 200,
                        "duration_ms": 18,
                        "body": "{\"ok\":true}"
                    }
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/replay/groups"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "groups": [{"id": "g1", "name": "Smoke"}]
                })))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/replay/groups"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "g2", "name": "Auth"})))
                .mount(&server)
                .await;
            Mock::given(method("PUT"))
                .and(path("/_bifrost/api/replay/groups/g1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "g1", "name": "SmokeV2"})))
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/_bifrost/api/replay/groups/g1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"deleted": true})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/replay/requests"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "requests": [{"id": "r1", "name": "Ping", "method": "GET", "url": "https://api.test/ping"}]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/replay/requests/r1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "data": {
                        "id": "r1",
                        "name": "Ping",
                        "method": "POST",
                        "url": "https://api.test/ping",
                        "headers": [{"key": "X-A", "value": "1", "enabled": true}],
                        "body": {"type": "raw", "content": "hi"}
                    }
                })))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/replay/requests"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "r2", "name": "Saved"})))
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/_bifrost/api/replay/requests/r1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"deleted": true})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/replay/history"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "history": [{"id": "h1", "method": "GET", "status": 200, "duration_ms": 12, "url": "https://api.test/ping"}]
                })))
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/_bifrost/api/replay/history/h1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"deleted": true})))
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/_bifrost/api/replay/history"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"cleared": true})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/replay/stats"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"requests": 1, "history": 1})))
                .mount(&server)
                .await;
            server
        });

        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));
        for args in [
            vec![
                "exec",
                "POST",
                "https://api.test/v1",
                "-H",
                "X-Test: 1",
                "-d",
                "hello",
                "--rule",
                "dev",
            ],
            vec!["exec", "GET", "https://api.test/v1", "--no-rules", "--json"],
            vec![
                "import-curl",
                "curl -H 'X-A:1' https://api.test/ping",
                "--save",
                "Imported",
                "--run",
            ],
            vec!["import-curl", "curl https://api.test/ping", "--json"],
            vec!["group", "list"],
            vec!["group", "list", "--json"],
            vec!["group", "add", "Auth"],
            vec!["group", "rename", "g1", "SmokeV2", "--json"],
            vec!["group", "delete", "g1"],
            vec!["request", "list", "--group-id", "g1"],
            vec!["request", "list", "--json"],
            vec!["request", "get", "r1"],
            vec!["request", "get", "r1", "--json"],
            vec![
                "request",
                "save",
                "Saved",
                "POST",
                "https://api.test/s",
                "-H",
                "X-K:V",
                "-d",
                "body",
            ],
            vec!["request", "run", "r1", "--json"],
            vec!["request", "delete", "r1"],
            vec!["history", "list", "--request-id", "r1"],
            vec!["history", "list", "--json"],
            vec!["history", "delete", "h1"],
            vec!["history", "clear", "--json"],
            vec!["stats"],
            vec!["stats", "--json"],
        ] {
            let inv = parse_rp(&args);
            let fmt = effective_format(inv.common.format, inv.common.json);
            assert_eq!(
                execute_replay_command(&client, inv.action, fmt, 2_000),
                EXIT_OK,
                "args={args:?}"
            );
        }

        let missing = parse_rp(&["import-curl"]);
        assert_eq!(
            execute_replay_command(&client, missing.action, DevtoolsFormat::Text, 1_000),
            EXIT_USAGE
        );

        let alias = Cli::try_parse_from(["bifrost", "rp", "stats", "--json"]).unwrap();
        assert!(matches!(alias.command, Some(Commands::Replay(_))));
    }

    #[test]
    fn replay_exec_handles_sse_and_saved_form_bodies() {
        crate::run_with_large_stack(replay_exec_handles_sse_and_saved_form_bodies_inner);
    }

    fn replay_exec_handles_sse_and_saved_form_bodies_inner() {
        assert_eq!(
            serialize_saved_replay_body(Some(&json!({
                "type": "x-www-form-urlencoded",
                "form_data": [
                    {"key": "a", "value": "1 2", "enabled": true},
                    {"key": "skip", "value": "x", "enabled": false},
                    {"key": "", "value": "empty-key", "enabled": true},
                    {"key": "b", "value": "x&y", "enabled": true}
                ]
            })))
            .unwrap(),
            Some("a=1+2&b=x%26y".to_string())
        );
        assert_eq!(
            serialize_saved_replay_body(Some(&json!({
                "type": "form-data",
                "form_data": [
                    {"key": "name", "value": "alice", "enabled": true},
                    {"key": "disabled", "value": "no", "enabled": false}
                ]
            })))
            .unwrap(),
            Some(r#"{"name":"alice"}"#.to_string())
        );
        assert_eq!(
            serialize_saved_replay_body(Some(&json!({"type": "none"}))).unwrap(),
            None
        );
        assert!(serialize_saved_replay_body(Some(&json!({"type": "binary"}))).is_err());
        assert!(serialize_saved_replay_body(Some(&json!({"type": "custom"}))).is_err());
        assert_eq!(serialize_saved_replay_body(None).unwrap(), None);
        assert_eq!(
            serialize_saved_replay_body(Some(&json!({
                "type": "form-data",
                "form_data": [{"key": "", "value": "ignored", "enabled": true}]
            })))
            .unwrap(),
            None
        );
        render_exec_result(
            &json!({
                "status": 200,
                "streaming": true,
                "event_count": 1,
                "truncated": true,
                "traffic_id": "",
                "events": [{"event": "message", "data": "x"}]
            }),
            DevtoolsFormat::Text,
        );

        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            let sse_body = concat!(
                ": ka\n\n",
                "event: message\n",
                "data: {\"type_\":\"connection\",\"traffic_id\":\"tr-sse-9\",\"applied_rules\":[]}\n\n",
                "event: message\n",
                "data: {\"delta\":\"ok\"}\n\n"
            );
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/replay/execute/unified"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_raw(sse_body, "text/event-stream"),
                )
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/replay/requests/form-req"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "data": {
                        "id": "form-req",
                        "method": "POST",
                        "url": "https://api.test/form",
                        "headers": [],
                        "body": {
                            "type": "x-www-form-urlencoded",
                            "form_data": [{"key": "k", "value": "v", "enabled": true}]
                        }
                    }
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/replay/requests/bin-req"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "data": {
                        "id": "bin-req",
                        "method": "POST",
                        "url": "https://api.test/bin",
                        "headers": [],
                        "body": {"type": "binary", "binary_file": "a.bin"}
                    }
                })))
                .mount(&server)
                .await;
            server
        });
        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));

        let inv_text = parse_rp(&["exec", "GET", "https://api.test/events"]);
        assert_eq!(
            execute_replay_command(&client, inv_text.action, DevtoolsFormat::Text, 2_000),
            EXIT_OK
        );
        let inv_json = parse_rp(&["exec", "GET", "https://api.test/events", "--json"]);
        assert_eq!(
            execute_replay_command(&client, inv_json.action, DevtoolsFormat::Json, 2_000),
            EXIT_OK
        );
        let inv_form = parse_rp(&["request", "run", "form-req", "--json"]);
        assert_eq!(
            execute_replay_command(&client, inv_form.action, DevtoolsFormat::Json, 2_000),
            EXIT_OK
        );
        let inv_bin = parse_rp(&["request", "run", "bin-req", "--json"]);
        assert_eq!(
            execute_replay_command(&client, inv_bin.action, DevtoolsFormat::Json, 2_000),
            EXIT_USAGE
        );
    }
}
