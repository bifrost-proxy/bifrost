use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::cli::{BreakpointCommands, BreakpointInvocation, DevtoolsFormat};

use super::agent_cli_http::{
    effective_format, parse_duration_ms, parse_header_pair, print_cli_error, print_json_value,
    read_optional_body, AdminJsonClient, AgentCliError, AgentCliResult, EXIT_OK, EXIT_TIMEOUT,
};

pub fn handle_breakpoint_command(port: u16, invocation: BreakpointInvocation) -> i32 {
    let format = effective_format(invocation.common.format, invocation.common.json);
    let timeout_ms = match parse_duration_ms(&invocation.common.timeout, 600_000) {
        Ok(ms) => ms,
        Err(err) => {
            print_cli_error(&err, format);
            return err.exit_code;
        }
    };
    let client = AdminJsonClient::new(port, Duration::from_millis(timeout_ms));
    execute_breakpoint_command(&client, invocation.action, format, timeout_ms)
}

pub fn execute_breakpoint_command(
    client: &AdminJsonClient,
    action: BreakpointCommands,
    format: DevtoolsFormat,
    timeout_ms: u64,
) -> i32 {
    match run_breakpoint(client, action, format, timeout_ms) {
        Ok(code) => code,
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn run_breakpoint(
    client: &AdminJsonClient,
    action: BreakpointCommands,
    format: DevtoolsFormat,
    timeout_ms: u64,
) -> AgentCliResult<i32> {
    match action {
        BreakpointCommands::Status => {
            let settings = client.get_json("/breakpoint/settings")?;
            let pending = client.get_json("/breakpoint/pending")?;
            let pending_count = pending.as_array().map(Vec::len).unwrap_or(0);
            let payload = json!({
                "ok": true,
                "settings": settings,
                "pending_count": pending_count,
            });
            match format {
                DevtoolsFormat::Text => {
                    println!("Breakpoint Status");
                    println!(
                        "  Enabled: {}",
                        settings["enabled"].as_bool().unwrap_or(false)
                    );
                    println!(
                        "  Max body bytes: {}",
                        settings["max_body_bytes"].as_u64().unwrap_or(0)
                    );
                    println!("  Pending paused exchanges: {pending_count}");
                }
                _ => print_json_value(&payload, format),
            }
            Ok(EXIT_OK)
        }
        BreakpointCommands::Enable => update_breakpoint_enabled(client, true, format),
        BreakpointCommands::Disable => update_breakpoint_enabled(client, false, format),
        BreakpointCommands::Config {
            enabled,
            max_body_bytes,
        } => {
            let current = client.get_json("/breakpoint/settings")?;
            let next_enabled =
                enabled.unwrap_or_else(|| current["enabled"].as_bool().unwrap_or(false));
            let next_max = max_body_bytes.unwrap_or_else(|| {
                current["max_body_bytes"].as_u64().unwrap_or(1024 * 1024) as usize
            });
            let updated = client.post_json(
                "/breakpoint/settings",
                &json!({ "enabled": next_enabled, "max_body_bytes": next_max }),
            )?;
            let payload = json!({ "ok": true, "settings": updated });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Updated breakpoint settings: enabled={}, max_body_bytes={}",
                        updated["enabled"].as_bool().unwrap_or(false),
                        updated["max_body_bytes"].as_u64().unwrap_or(0),
                    );
                }
                _ => print_json_value(&payload, format),
            }
            Ok(EXIT_OK)
        }
        BreakpointCommands::Pending => {
            let pending = client.get_json("/breakpoint/pending")?;
            let items = pending.as_array().cloned().unwrap_or_default();
            let payload = json!({ "ok": true, "total": items.len(), "pending": items });
            match format {
                DevtoolsFormat::Text => {
                    if items.is_empty() {
                        println!("No paused breakpoint exchanges.");
                    } else {
                        for item in &items {
                            println!(
                                "{}  [{}]  {} {}",
                                item["request_id"].as_str().unwrap_or("-"),
                                item["phase"].as_str().unwrap_or("-"),
                                item["method"].as_str().unwrap_or("-"),
                                item["url"].as_str().unwrap_or("-"),
                            );
                        }
                    }
                }
                DevtoolsFormat::Ndjson => {
                    for item in items {
                        print_json_value(&item, DevtoolsFormat::Ndjson);
                    }
                }
                _ => print_json_value(&payload, format),
            }
            Ok(EXIT_OK)
        }
        BreakpointCommands::Wait {
            host,
            path,
            method,
            phase,
            interval,
        } => {
            let interval_ms = parse_duration_ms(&interval, 30_000)?;
            let started = Instant::now();
            let deadline = started + Duration::from_millis(timeout_ms);
            loop {
                let pending = client.get_json("/breakpoint/pending")?;
                let items = pending.as_array().cloned().unwrap_or_default();
                if let Some(matched) = items.into_iter().find(|item| {
                    pending_matches(
                        item,
                        host.as_deref(),
                        path.as_deref(),
                        method.as_deref(),
                        phase.as_deref(),
                    )
                }) {
                    let payload = json!({
                        "ok": true,
                        "matched": true,
                        "waited_ms": started.elapsed().as_millis() as u64,
                        "item": matched,
                    });
                    match format {
                        DevtoolsFormat::Text => {
                            println!(
                                "Matched breakpoint {} [{}] {} {} ({}ms)",
                                payload["item"]["request_id"].as_str().unwrap_or("-"),
                                payload["item"]["phase"].as_str().unwrap_or("-"),
                                payload["item"]["method"].as_str().unwrap_or("-"),
                                payload["item"]["url"].as_str().unwrap_or("-"),
                                payload["waited_ms"].as_u64().unwrap_or(0),
                            );
                        }
                        _ => print_json_value(&payload, format),
                    }
                    return Ok(EXIT_OK);
                }
                if Instant::now() >= deadline {
                    let payload = json!({
                        "ok": false,
                        "matched": false,
                        "waited_ms": started.elapsed().as_millis() as u64,
                    });
                    match format {
                        DevtoolsFormat::Text => {
                            eprintln!(
                                "Timed out waiting for breakpoint after {}ms",
                                payload["waited_ms"].as_u64().unwrap_or(0)
                            );
                        }
                        _ => print_json_value(&payload, format),
                    }
                    return Ok(EXIT_TIMEOUT);
                }
                let sleep_dur = Duration::from_millis(interval_ms)
                    .min(deadline.saturating_duration_since(Instant::now()));
                std::thread::sleep(sleep_dur);
            }
        }
        BreakpointCommands::Resume {
            request_id,
            phase,
            method,
            url,
            status,
            set_headers,
            del_headers,
            body,
            body_file,
            stdin,
        } => {
            let need_pending =
                phase.is_none() || !set_headers.is_empty() || !del_headers.is_empty();
            let pending_item = if need_pending {
                let pending = client.get_json("/breakpoint/pending")?;
                pending.as_array().and_then(|arr| {
                    arr.iter()
                        .find(|item| item["request_id"].as_str() == Some(request_id.as_str()))
                        .cloned()
                })
            } else {
                None
            };

            let resolved_phase = phase
                .or_else(|| {
                    pending_item
                        .as_ref()
                        .and_then(|item| item["phase"].as_str().map(str::to_string))
                })
                .ok_or_else(|| {
                    AgentCliError::new(
                        "NOT_FOUND",
                        format!("paused breakpoint '{request_id}' not found; pass --phase or inspect `breakpoint pending`"),
                    )
                })?;

            let mut req_body = serde_json::Map::new();
            req_body.insert("request_id".to_string(), json!(request_id));
            req_body.insert("phase".to_string(), json!(resolved_phase));
            if let Some(m) = method {
                req_body.insert("method".to_string(), json!(m));
            }
            if let Some(u) = url {
                req_body.insert("url".to_string(), json!(u));
            }
            if let Some(st) = status {
                req_body.insert("status".to_string(), json!(st));
            }
            if !set_headers.is_empty() || !del_headers.is_empty() {
                let merged =
                    merge_breakpoint_headers(pending_item.as_ref(), &set_headers, &del_headers)?;
                req_body.insert("headers".to_string(), json!(merged));
            }
            if let Some(body_str) =
                read_optional_body(body, body_file.as_deref(), stdin, "breakpoint body")?
            {
                req_body.insert("body".to_string(), json!(body_str));
            }

            let resp = client.post_json("/breakpoint/resume", &Value::Object(req_body))?;
            let payload = json!({ "ok": true, "result": resp });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Resumed breakpoint {} [{}]",
                        resp["request_id"].as_str().unwrap_or(&request_id),
                        resp["phase"].as_str().unwrap_or("-"),
                    );
                }
                _ => print_json_value(&payload, format),
            }
            Ok(EXIT_OK)
        }
    }
}

fn update_breakpoint_enabled(
    client: &AdminJsonClient,
    enabled: bool,
    format: DevtoolsFormat,
) -> AgentCliResult<i32> {
    let current = client.get_json("/breakpoint/settings")?;
    let max_body_bytes = current["max_body_bytes"].as_u64().unwrap_or(1024 * 1024);
    let updated = client.post_json(
        "/breakpoint/settings",
        &json!({ "enabled": enabled, "max_body_bytes": max_body_bytes }),
    )?;
    let payload = json!({ "ok": true, "settings": updated });
    match format {
        DevtoolsFormat::Text => {
            println!(
                "Breakpoint interception {}",
                if enabled { "enabled" } else { "disabled" }
            );
        }
        _ => print_json_value(&payload, format),
    }
    Ok(EXIT_OK)
}

pub fn pending_matches(
    item: &Value,
    host: Option<&str>,
    path: Option<&str>,
    method: Option<&str>,
    phase: Option<&str>,
) -> bool {
    let url = item["url"].as_str().unwrap_or("");
    if let Some(h) = host {
        if !url.contains(h) {
            return false;
        }
    }
    if let Some(p) = path {
        if !url.contains(p) {
            return false;
        }
    }
    if let Some(m) = method {
        if !item["method"]
            .as_str()
            .unwrap_or("")
            .eq_ignore_ascii_case(m)
        {
            return false;
        }
    }
    if let Some(ph) = phase {
        if !item["phase"]
            .as_str()
            .unwrap_or("")
            .eq_ignore_ascii_case(ph)
        {
            return false;
        }
    }
    true
}

pub fn merge_breakpoint_headers(
    pending_item: Option<&Value>,
    set_headers: &[String],
    del_headers: &[String],
) -> AgentCliResult<Vec<(String, String)>> {
    let mut headers: Vec<(String, String)> = pending_item
        .and_then(|item| item.get("headers").and_then(Value::as_array))
        .map(|arr| {
            arr.iter()
                .filter_map(|pair| {
                    let items = pair.as_array()?;
                    Some((
                        items.first()?.as_str()?.to_string(),
                        items.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();

    if !del_headers.is_empty() {
        headers.retain(|(k, _)| {
            !del_headers
                .iter()
                .any(|del| k.eq_ignore_ascii_case(del.trim()))
        });
    }
    for raw in set_headers {
        let (name, val) = parse_header_pair(raw)?;
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case(&name));
        headers.push((name, val));
    }
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use crate::commands::agent_cli_http::{EXIT_ERR, EXIT_USAGE};
    use clap::Parser;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn parse_bp(args: &[&str]) -> BreakpointInvocation {
        let mut full = vec!["bifrost", "breakpoint"];
        full.extend_from_slice(args);
        let cli = Cli::try_parse_from(full).expect("parse breakpoint args");
        match cli.command {
            Some(Commands::Breakpoint(inv)) => *inv,
            _ => panic!("expected breakpoint command"),
        }
    }

    #[test]
    fn breakpoint_header_merge_and_matching_helpers() {
        let item = json!({
            "request_id": "req-1",
            "phase": "request",
            "method": "POST",
            "url": "https://api.demo.test/v1/orders",
            "headers": [["Content-Type", "application/json"], ["X-Old", "1"]]
        });
        assert!(pending_matches(
            &item,
            Some("api.demo.test"),
            Some("/orders"),
            Some("post"),
            Some("request"),
        ));
        assert!(!pending_matches(
            &item,
            Some("other.test"),
            None,
            None,
            None
        ));
        assert!(!pending_matches(&item, None, Some("/nope"), None, None));
        assert!(!pending_matches(&item, None, None, Some("GET"), None));
        assert!(!pending_matches(&item, None, None, None, Some("response")));

        let merged = merge_breakpoint_headers(
            Some(&item),
            &[
                "X-New: 2".to_string(),
                "Content-Type: text/plain".to_string(),
            ],
            &["x-old".to_string()],
        )
        .unwrap();
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|(k, v)| k == "X-New" && v == "2"));
        assert!(merged
            .iter()
            .any(|(k, v)| k == "Content-Type" && v == "text/plain"));
    }

    #[test]
    fn breakpoint_cli_end_to_end_wiremock() {
        crate::run_with_large_stack(breakpoint_cli_end_to_end_wiremock_inner);
    }

    fn breakpoint_cli_end_to_end_wiremock_inner() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/breakpoint/settings"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "enabled": true,
                    "max_body_bytes": 1048576
                })))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/breakpoint/settings"))
                .respond_with(|req: &wiremock::Request| {
                    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                    ResponseTemplate::new(200).set_body_json(body)
                })
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/breakpoint/pending"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                    "request_id": "bp-1",
                    "phase": "response",
                    "method": "GET",
                    "url": "https://api.demo.test/v1/profile",
                    "headers": [["X-Orig", "yes"]]
                }])))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/breakpoint/resume"))
                .respond_with(|req: &wiremock::Request| {
                    let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                    ResponseTemplate::new(200).set_body_json(json!({
                        "resumed": true,
                        "request_id": body["request_id"],
                        "phase": body["phase"]
                    }))
                })
                .mount(&server)
                .await;
            server
        });

        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));
        for args in [
            vec!["status"],
            vec!["status", "--json"],
            vec!["enable"],
            vec!["disable", "--json"],
            vec!["config", "--enabled", "true", "--max-body-bytes", "2097152"],
            vec!["config", "--json"],
            vec!["pending"],
            vec!["pending", "--json"],
            vec!["pending", "--format", "ndjson"],
            vec!["wait", "--host", "api.demo.test", "--phase", "response"],
            vec!["wait", "--path", "/profile", "--json"],
            vec![
                "resume",
                "bp-1",
                "--status",
                "201",
                "--set-header",
                "X-Injected:1",
                "--del-header",
                "X-Orig",
                "--body",
                "{\"patched\":true}",
            ],
            vec![
                "resume",
                "bp-1",
                "--phase",
                "request",
                "--method",
                "POST",
                "--url",
                "https://api.demo.test/v2",
                "--json",
            ],
        ] {
            let inv = parse_bp(&args);
            let fmt = effective_format(inv.common.format, inv.common.json);
            assert_eq!(
                execute_breakpoint_command(&client, inv.action, fmt, 1_000),
                EXIT_OK,
                "args={args:?}"
            );
        }

        // Timeout case
        let inv_to = parse_bp(&[
            "wait",
            "--host",
            "never.match",
            "--interval",
            "50ms",
            "--json",
        ]);
        assert_eq!(
            execute_breakpoint_command(&client, inv_to.action, DevtoolsFormat::Json, 120),
            EXIT_TIMEOUT
        );

        // Missing pending request_id without --phase
        let inv_missing = parse_bp(&["resume", "bp-missing", "--json"]);
        assert_eq!(
            execute_breakpoint_command(&client, inv_missing.action, DevtoolsFormat::Json, 500),
            EXIT_ERR
        );

        // Invalid header syntax -> EXIT_USAGE
        let inv_bad_hdr = parse_bp(&["resume", "bp-1", "--set-header", "no-colon"]);
        assert_eq!(
            execute_breakpoint_command(&client, inv_bad_hdr.action, DevtoolsFormat::Text, 500),
            EXIT_USAGE
        );

        // Alias `bp` works
        let alias = Cli::try_parse_from(["bifrost", "bp", "status", "--json"]).unwrap();
        assert!(matches!(alias.command, Some(Commands::Breakpoint(_))));
    }
}
