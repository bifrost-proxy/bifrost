use std::io::Read;
use std::time::Duration;

use colored::Colorize;
use serde_json::{json, Value};

use bifrost_core::{BifrostError, Result};

use super::{api_url, http_delete, http_get, DEFAULT_IM_PROVIDER_ID};

const OWNER_APPROVAL_URL_ENV: &str = "BIFROST_OWNER_APPROVAL_URL";
const OWNER_APPROVAL_TOKEN_ENV: &str = "BIFROST_OWNER_APPROVAL_TOKEN";
const HOOK_HTTP_CONNECT_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwnerGrantsListArgs {
    pub(super) provider_id: String,
    pub(super) json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwnerGrantsRevokeArgs {
    pub(super) provider_id: String,
    pub(super) grant_id: String,
    pub(super) json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OwnerGrantsClearArgs {
    pub(super) provider_id: String,
    pub(super) json: bool,
}

pub(super) fn handle_im_owner_grants(host: &str, port: u16, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("list") => {
            let parsed = parse_owner_grants_list_args(&args[1..])?;
            let url = api_url(
                host,
                port,
                &format!(
                    "/providers/{}/owner-grants",
                    urlencoding::encode(&parsed.provider_id)
                ),
            );
            let resp = http_get(&url)?;
            if parsed.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.to_string())
                );
            } else {
                print_owner_grants_table(&parsed.provider_id, &resp);
            }
            Ok(())
        }
        Some("revoke") => {
            let parsed = parse_owner_grants_revoke_args(&args[1..])?;
            let url = api_url(
                host,
                port,
                &format!(
                    "/providers/{}/owner-grants/{}",
                    urlencoding::encode(&parsed.provider_id),
                    urlencoding::encode(&parsed.grant_id)
                ),
            );
            let resp = http_delete(&url)?;
            if parsed.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.to_string())
                );
            } else {
                println!(
                    "{} Revoked Owner grant '{}' on provider '{}'.",
                    "✓".bright_green(),
                    parsed.grant_id,
                    parsed.provider_id
                );
            }
            Ok(())
        }
        Some("clear") => {
            let parsed = parse_owner_grants_clear_args(&args[1..])?;
            let url = api_url(
                host,
                port,
                &format!(
                    "/providers/{}/owner-grants",
                    urlencoding::encode(&parsed.provider_id)
                ),
            );
            let resp = http_delete(&url)?;
            if parsed.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&resp).unwrap_or_else(|_| resp.to_string())
                );
            } else {
                let removed = resp["removed"].as_u64().unwrap_or(0);
                println!(
                    "{} Cleared {} Owner grant(s) on provider '{}'.",
                    "✓".bright_green(),
                    removed,
                    parsed.provider_id
                );
            }
            Ok(())
        }
        _ => {
            println!("Usage: bifrost im owner-grants <list|revoke|clear> --provider <ID> [--json]");
            Ok(())
        }
    }
}

pub(super) fn parse_owner_grants_list_args(args: &[String]) -> Result<OwnerGrantsListArgs> {
    let mut provider_id = DEFAULT_IM_PROVIDER_ID.to_string();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                i += 1;
                let value = args.get(i).ok_or_else(|| {
                    BifrostError::Config("--provider requires a provider ID".to_string())
                })?;
                provider_id = value.trim().to_string();
            }
            "--json" => json = true,
            "--format" => {
                i += 1;
                if let Some(fmt) = args.get(i) {
                    json = matches!(fmt.as_str(), "json" | "json-pretty");
                }
            }
            other if !other.starts_with('-') => {
                provider_id = other.trim().to_string();
            }
            other => {
                return Err(BifrostError::Config(format!(
                    "unknown option for owner-grants list: {other}"
                )));
            }
        }
        i += 1;
    }
    if provider_id.is_empty() {
        return Err(BifrostError::Config("provider ID is required".to_string()));
    }
    Ok(OwnerGrantsListArgs { provider_id, json })
}

pub(super) fn parse_owner_grants_revoke_args(args: &[String]) -> Result<OwnerGrantsRevokeArgs> {
    let mut provider_id = DEFAULT_IM_PROVIDER_ID.to_string();
    let mut grant_id = String::new();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                i += 1;
                let value = args.get(i).ok_or_else(|| {
                    BifrostError::Config("--provider requires a provider ID".to_string())
                })?;
                provider_id = value.trim().to_string();
            }
            "--json" => json = true,
            "--format" => {
                i += 1;
                if let Some(fmt) = args.get(i) {
                    json = matches!(fmt.as_str(), "json" | "json-pretty");
                }
            }
            other if !other.starts_with('-') && grant_id.is_empty() => {
                grant_id = other.trim().to_string();
            }
            other => {
                return Err(BifrostError::Config(format!(
                    "unknown argument for owner-grants revoke: {other}"
                )));
            }
        }
        i += 1;
    }
    if grant_id.is_empty() {
        return Err(BifrostError::Config(
            "grant ID is required: bifrost im owner-grants revoke <GRANT_ID> --provider <ID>"
                .to_string(),
        ));
    }
    if provider_id.is_empty() {
        return Err(BifrostError::Config("provider ID is required".to_string()));
    }
    Ok(OwnerGrantsRevokeArgs {
        provider_id,
        grant_id,
        json,
    })
}

pub(super) fn parse_owner_grants_clear_args(args: &[String]) -> Result<OwnerGrantsClearArgs> {
    let mut provider_id = DEFAULT_IM_PROVIDER_ID.to_string();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                i += 1;
                let value = args.get(i).ok_or_else(|| {
                    BifrostError::Config("--provider requires a provider ID".to_string())
                })?;
                provider_id = value.trim().to_string();
            }
            "--json" => json = true,
            "--format" => {
                i += 1;
                if let Some(fmt) = args.get(i) {
                    json = matches!(fmt.as_str(), "json" | "json-pretty");
                }
            }
            other if !other.starts_with('-') => {
                provider_id = other.trim().to_string();
            }
            other => {
                return Err(BifrostError::Config(format!(
                    "unknown option for owner-grants clear: {other}"
                )));
            }
        }
        i += 1;
    }
    if provider_id.is_empty() {
        return Err(BifrostError::Config("provider ID is required".to_string()));
    }
    Ok(OwnerGrantsClearArgs { provider_id, json })
}

fn format_grant_scope_cell(grant: &Value) -> String {
    let scope = grant["scope"].as_str().unwrap_or("-");
    if scope == "multi_use" {
        if let Some(max_uses) = grant["max_uses"].as_u64() {
            let used = grant["use_count"].as_u64().unwrap_or(0);
            return format!("multi_use({used}/{max_uses})");
        }
    }
    scope.to_string()
}

fn print_owner_grants_table(provider_id: &str, resp: &Value) {
    let empty = vec![];
    let grants = resp.as_array().unwrap_or(&empty);
    if grants.is_empty() {
        println!(
            "{}",
            format!("No active Owner grants for provider '{provider_id}'.").dimmed()
        );
        return;
    }
    println!(
        "{:<16} {:<20} {:<22} {:<18} {:<16} {}",
        "GRANT_ID".bold(),
        "CHAT_ID".bold(),
        "REQUESTER".bold(),
        "SCOPE".bold(),
        "RISK".bold(),
        "PATTERN".bold()
    );
    println!("{}", "─".repeat(114));
    for grant in grants {
        println!(
            "{:<16} {:<20} {:<22} {:<18} {:<16} {}",
            grant["grant_id"].as_str().unwrap_or("-"),
            grant["chat_id"].as_str().unwrap_or("-"),
            grant["requester_open_id"].as_str().unwrap_or("-"),
            format_grant_scope_cell(grant),
            grant["risk_tier"].as_str().unwrap_or("-"),
            grant["action_pattern"].as_str().unwrap_or("-"),
        );
    }
}

/// Hidden `PreToolUse` hook bridge (`bifrost im owner-approval-hook`) invoked by
/// runners supporting PreToolUse hooks (Claude Code / TraeX).
///
/// Fails closed (exit code 2 + deny JSON) on denial, timeout, or transport failure.
pub(super) fn handle_im_owner_approval_hook() -> Result<()> {
    let url = std::env::var(OWNER_APPROVAL_URL_ENV).ok();
    let token = std::env::var(OWNER_APPROVAL_TOKEN_ENV).ok();
    if url.as_deref().map(str::trim).unwrap_or_default().is_empty()
        && token
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .is_empty()
    {
        return Ok(());
    }

    let mut stdin_buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_buf);
    let outcome = evaluate_pretooluse_hook(
        &stdin_buf,
        url.as_deref().unwrap_or_default(),
        token.as_deref().unwrap_or_default(),
    );
    match outcome {
        HookOutcome::Allow => Ok(()),
        HookOutcome::Skip { reason } => {
            let skip_json = build_pretooluse_skip_json(&reason);
            println!("{skip_json}");
            eprintln!("Bifrost Owner Authorization skipped tool call (turn continues): {reason}");
            std::process::exit(2);
        }
        HookOutcome::DenyAndStop { reason } => {
            let stop_json = build_pretooluse_deny_and_stop_json(&reason);
            println!("{stop_json}");
            eprintln!("Bifrost Owner Authorization denied tool call and stopped turn: {reason}");
            std::process::exit(2);
        }
        HookOutcome::Deny { reason } => {
            let deny_json = build_pretooluse_deny_json(&reason);
            println!("{deny_json}");
            eprintln!("Bifrost Owner Authorization denied tool call: {reason}");
            std::process::exit(2);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HookOutcome {
    Allow,
    Skip { reason: String },
    Deny { reason: String },
    DenyAndStop { reason: String },
}

pub(super) fn build_pretooluse_deny_json(reason: &str) -> Value {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
}

pub(super) fn build_pretooluse_skip_json(reason: &str) -> Value {
    json!({
        "continue": true,
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
}

pub(super) fn build_pretooluse_deny_and_stop_json(reason: &str) -> Value {
    json!({
        "continue": false,
        "stopReason": reason,
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason,
        }
    })
}

pub(super) fn extract_hook_check_payload(raw_stdin: &str) -> Value {
    let parsed: Value = serde_json::from_str(raw_stdin.trim()).unwrap_or_else(|_| json!({}));
    let tool_name = parsed
        .get("tool_name")
        .or_else(|| parsed.get("toolName"))
        .or_else(|| parsed.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let tool_input = parsed
        .get("tool_input")
        .or_else(|| parsed.get("toolInput"))
        .or_else(|| parsed.get("input"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let command = tool_input
        .get("command")
        .or_else(|| tool_input.get("cmd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string);
    let cwd = parsed
        .get("cwd")
        .or_else(|| tool_input.get("cwd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.display().to_string())
        });

    let mut paths = Vec::<String>::new();
    for key in [
        "file_path",
        "filePath",
        "path",
        "target_file",
        "notebook_path",
        "directory",
    ] {
        if let Some(val) = tool_input
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            paths.push(val.to_string());
        }
    }
    if let Some(arr) = tool_input.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|v| !v.is_empty()) {
                paths.push(s.to_string());
            }
        }
    }

    let is_file_change = tool_name.as_deref().is_some_and(|name| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "write" | "edit" | "multiedit" | "notebookedit" | "apply_patch" | "filechange"
        )
    });

    json!({
        "toolName": tool_name,
        "command": command,
        "paths": paths,
        "cwd": cwd,
        "isFileChange": is_file_change,
    })
}

pub(super) fn evaluate_pretooluse_hook(raw_stdin: &str, url: &str, token: &str) -> HookOutcome {
    let url = url.trim();
    let token = token.trim();
    if url.is_empty() || token.is_empty() {
        return HookOutcome::Deny {
            reason: "Owner approval hook environment is incomplete (fail-closed).".to_string(),
        };
    }

    let payload = extract_hook_check_payload(raw_stdin);
    // No total request/read timeout: Owner approval waits indefinitely by default
    // until Owner decides or the turn is stopped/cancelled.
    let agent = bifrost_core::admin_http::AgentBuilder::default()
        .timeout_connect(Duration::from_secs(HOOK_HTTP_CONNECT_TIMEOUT_SECS))
        .build();
    let response = match agent
        .post(url)
        .set("Authorization", &format!("Bearer {token}"))
        .send_json(&payload)
    {
        Ok(resp) => resp,
        Err(bifrost_core::admin_http::Error::Status(status, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            return HookOutcome::Deny {
                reason: format!("Owner approval endpoint rejected request (HTTP {status}): {body}"),
            };
        }
        Err(err) => {
            return HookOutcome::Deny {
                reason: format!("Failed to reach Owner approval endpoint (fail-closed): {err}"),
            };
        }
    };

    let body_str = match response.into_string() {
        Ok(s) => s,
        Err(err) => {
            return HookOutcome::Deny {
                reason: format!("Failed to read Owner approval response (fail-closed): {err}"),
            };
        }
    };
    let parsed: Value = match serde_json::from_str(&body_str) {
        Ok(v) => v,
        Err(err) => {
            return HookOutcome::Deny {
                reason: format!("Invalid Owner approval JSON response (fail-closed): {err}"),
            };
        }
    };
    if parsed.get("allowed").and_then(Value::as_bool) == Some(true) {
        HookOutcome::Allow
    } else if parsed.get("stopTurn").and_then(Value::as_bool) == Some(true)
        || parsed.get("decision").and_then(Value::as_str) == Some("deny_and_stop")
    {
        let reason = parsed
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("Owner denied this action and stopped the running turn.")
            .to_string();
        HookOutcome::DenyAndStop { reason }
    } else if parsed.get("skipped").and_then(Value::as_bool) == Some(true)
        || parsed.get("decision").and_then(Value::as_str) == Some("skip")
    {
        let reason = parsed
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("该风险操作已被跳过，请在不执行该动作的前提下继续完成剩余分析或回复。")
            .to_string();
        HookOutcome::Skip { reason }
    } else {
        let reason = parsed
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("Denied by Owner authorization policy")
            .to_string();
        HookOutcome::Deny { reason }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::im::{
        handle_im_command, parse_provider_add_args, parse_provider_update_args,
    };
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn host_port(server: &MockServer) -> (String, u16) {
        let uri = server.uri();
        let rest = uri.strip_prefix("http://").unwrap();
        let (host, port) = rest.split_once(':').unwrap();
        (host.to_string(), port.parse().unwrap())
    }

    #[test]
    fn provider_add_and_update_parse_owner_auth_enabled_flag() {
        let add = parse_provider_add_args(
            "feishu-main",
            &[
                "--type".into(),
                "feishu".into(),
                "--owner-open-id".into(),
                "ou_owner".into(),
                "--owner-auth-enabled".into(),
                "false".into(),
            ],
        )
        .expect("parse add");
        assert_eq!(add.owner_auth_enabled, Some(false));
        let body = add.into_create_body();
        assert_eq!(body["owner_auth_enabled"], json!(false));

        let upd = parse_provider_update_args(&[
            "--owner-open-id".into(),
            "ou_owner_2".into(),
            "--owner-auth-enabled".into(),
            "true".into(),
        ])
        .expect("parse update");
        assert_eq!(upd["owner_open_id"], json!("ou_owner_2"));
        assert_eq!(upd["owner_auth_enabled"], json!(true));

        let bad = parse_provider_update_args(&["--owner-auth-enabled".into(), "maybe".into()]);
        assert!(bad.is_err());
    }

    #[test]
    fn owner_grants_arg_parsers_validate_required_flags() {
        let list = parse_owner_grants_list_args(&[
            "--provider".into(),
            "feishu-main".into(),
            "--json".into(),
        ])
        .unwrap();
        assert_eq!(list.provider_id, "feishu-main");
        assert!(list.json);

        let revoke = parse_owner_grants_revoke_args(&[
            "og_123".into(),
            "--provider".into(),
            "feishu-main".into(),
        ])
        .unwrap();
        assert_eq!(revoke.grant_id, "og_123");
        assert_eq!(revoke.provider_id, "feishu-main");

        assert!(
            parse_owner_grants_revoke_args(&["--provider".into(), "feishu-main".into()]).is_err()
        );

        let clear = parse_owner_grants_clear_args(&[
            "--provider".into(),
            "feishu-main".into(),
            "--format".into(),
            "json".into(),
        ])
        .unwrap();
        assert_eq!(clear.provider_id, "feishu-main");
        assert!(clear.json);
    }

    #[test]
    fn extract_hook_payload_and_deny_json_handle_claude_and_traex_shapes() {
        let payload = extract_hook_check_payload(
            r#"{"tool_name":"Read","tool_input":{"file_path":"/Users/test/.ssh/id_rsa"},"cwd":"/tmp/ws"}"#,
        );
        assert_eq!(payload["toolName"], "Read");
        assert_eq!(payload["paths"], json!(["/Users/test/.ssh/id_rsa"]));
        assert_eq!(payload["cwd"], "/tmp/ws");
        assert_eq!(payload["isFileChange"], false);

        let write_payload = extract_hook_check_payload(
            r#"{"toolName":"Edit","toolInput":{"target_file":"src/lib.rs"}}"#,
        );
        assert_eq!(write_payload["isFileChange"], true);
        assert_eq!(write_payload["paths"], json!(["src/lib.rs"]));

        let deny = build_pretooluse_deny_json("Owner denied");
        assert_eq!(deny["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(deny["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            deny["hookSpecificOutput"]["permissionDecisionReason"],
            "Owner denied"
        );

        let skip = build_pretooluse_skip_json("skipped guidance");
        assert_eq!(skip["continue"], true);
        assert_eq!(skip["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            skip["hookSpecificOutput"]["permissionDecisionReason"],
            "skipped guidance"
        );

        let stop = build_pretooluse_deny_and_stop_json("stopped");
        assert_eq!(stop["continue"], false);
        assert_eq!(stop["stopReason"], "stopped");
        assert_eq!(stop["hookSpecificOutput"]["permissionDecision"], "deny");
    }

    #[tokio::test]
    async fn owner_grants_cli_and_hook_talk_to_admin_endpoints() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(
                "/_bifrost/api/im-gateway/providers/feishu-main/owner-grants",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "grant_id": "og_abc",
                    "provider_id": "feishu-main",
                    "requester_open_id": "ou_guest",
                    "granted_by_open_id": "ou_owner",
                    "scope": "always",
                    "risk_tier": "write",
                    "action_pattern": "cmd:cargo test",
                    "summary": "cargo test",
                    "created_at": 1000
                }
            ])))
            .mount(&server)
            .await;

        Mock::given(method("DELETE"))
            .and(path(
                "/_bifrost/api/im-gateway/providers/feishu-main/owner-grants/og_abc",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "success": true })))
            .mount(&server)
            .await;

        Mock::given(method("DELETE"))
            .and(path(
                "/_bifrost/api/im-gateway/providers/feishu-main/owner-grants",
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "success": true, "removed": 1 })),
            )
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path(
                "/_bifrost/api/im-gateway/internal/owner-approval/check",
            ))
            .and(header("authorization", "Bearer tok_ok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "decision": "allow",
                "allowed": true,
                "stopTurn": false,
                "riskTier": "public_read",
                "actionPattern": "read_tool:read",
                "reason": "ok"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path(
                "/_bifrost/api/im-gateway/internal/owner-approval/check",
            ))
            .and(header("authorization", "Bearer tok_skip"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "decision": "skip",
                "allowed": false,
                "skipped": true,
                "stopTurn": false,
                "riskTier": "write",
                "actionPattern": "cmd:cargo test",
                "reason": "该风险操作已被跳过，请在不执行该动作的前提下继续完成剩余分析或回复。"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path(
                "/_bifrost/api/im-gateway/internal/owner-approval/check",
            ))
            .and(header("authorization", "Bearer tok_stop"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "decision": "deny_and_stop",
                "allowed": false,
                "skipped": false,
                "stopTurn": true,
                "riskTier": "critical_sensitive",
                "actionPattern": "critical_path:~/.ssh/",
                "reason": "Owner stopped turn"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path(
                "/_bifrost/api/im-gateway/internal/owner-approval/check",
            ))
            .and(header("authorization", "Bearer tok_deny"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "decision": "deny",
                "allowed": false,
                "stopTurn": false,
                "riskTier": "critical_sensitive",
                "actionPattern": "critical_path:~/.ssh/",
                "reason": "Owner denied"
            })))
            .mount(&server)
            .await;

        let (host, port) = host_port(&server);
        let check_url = format!(
            "{}/_bifrost/api/im-gateway/internal/owner-approval/check",
            server.uri()
        );

        let result = tokio::task::spawn_blocking(move || {
            handle_im_command(
                &host,
                port,
                &[
                    "owner-grants".into(),
                    "list".into(),
                    "--provider".into(),
                    "feishu-main".into(),
                ],
            )
            .expect("list table");
            handle_im_command(
                &host,
                port,
                &[
                    "owner-grants".into(),
                    "list".into(),
                    "--provider".into(),
                    "feishu-main".into(),
                    "--json".into(),
                ],
            )
            .expect("list json");
            handle_im_command(
                &host,
                port,
                &[
                    "owner-grants".into(),
                    "revoke".into(),
                    "og_abc".into(),
                    "--provider".into(),
                    "feishu-main".into(),
                ],
            )
            .expect("revoke");
            handle_im_command(
                &host,
                port,
                &[
                    "owner-grants".into(),
                    "clear".into(),
                    "--provider".into(),
                    "feishu-main".into(),
                ],
            )
            .expect("clear");
            handle_im_command(&host, port, &["owner-grants".into(), "--help".into()])
                .expect("help");

            let allow = evaluate_pretooluse_hook(
                r#"{"tool_name":"Read","tool_input":{"file_path":"src/main.rs"}}"#,
                &check_url,
                "tok_ok",
            );
            assert_eq!(allow, HookOutcome::Allow);

            let deny = evaluate_pretooluse_hook(
                r#"{"tool_name":"Read","tool_input":{"file_path":"~/.ssh/id_rsa"}}"#,
                &check_url,
                "tok_deny",
            );
            assert!(matches!(deny, HookOutcome::Deny { .. }));

            let skip = evaluate_pretooluse_hook(
                r#"{"tool_name":"Bash","tool_input":{"command":"cargo test"}}"#,
                &check_url,
                "tok_skip",
            );
            assert!(matches!(skip, HookOutcome::Skip { .. }));

            let stop = evaluate_pretooluse_hook(
                r#"{"tool_name":"Read","tool_input":{"file_path":"~/.ssh/id_rsa"}}"#,
                &check_url,
                "tok_stop",
            );
            assert!(matches!(stop, HookOutcome::DenyAndStop { .. }));

            assert_eq!(
                format_grant_scope_cell(&json!({
                    "scope": "multi_use",
                    "use_count": 2,
                    "max_uses": 5
                })),
                "multi_use(2/5)"
            );
            assert_eq!(
                format_grant_scope_cell(&json!({ "scope": "session_always" })),
                "session_always"
            );

            // Fail closed on missing token or unreachable URL
            assert!(matches!(
                evaluate_pretooluse_hook("{}", &check_url, ""),
                HookOutcome::Deny { .. }
            ));
            assert!(matches!(
                evaluate_pretooluse_hook("{}", "http://127.0.0.1:1/nope", "tok_ok"),
                HookOutcome::Deny { .. }
            ));

            // Additional CLI coverage: revoke/clear --json, unknown subcommand, help variants,
            // HTTP 401 & invalid JSON responses, empty table, arg parser errors
            handle_im_command(
                &host,
                port,
                &[
                    "owner-grants".into(),
                    "revoke".into(),
                    "og_abc".into(),
                    "--provider".into(),
                    "feishu-main".into(),
                    "--json".into(),
                ],
            )
            .expect("revoke json");
            handle_im_command(
                &host,
                port,
                &[
                    "owner-grants".into(),
                    "clear".into(),
                    "--provider".into(),
                    "feishu-main".into(),
                    "--json".into(),
                ],
            )
            .expect("clear json");
            handle_im_command(&host, port, &["owner-grants".into(), "unknown".into()])
                .expect("usage fallback");
            for sub in ["list", "revoke", "clear"] {
                handle_im_command(
                    &host,
                    port,
                    &["owner-grants".into(), sub.into(), "--help".into()],
                )
                .expect("sub help");
            }
            print_owner_grants_table("feishu-main", &json!([]));
            assert!(parse_owner_grants_list_args(&["--bad".into()]).is_err());
            assert!(parse_owner_grants_list_args(&["--provider".into()]).is_err());
            assert!(parse_owner_grants_list_args(&[
                "feishu-pos".into(),
                "--format".into(),
                "json".into()
            ])
            .is_ok());
            assert!(parse_owner_grants_revoke_args(&["og_1".into(), "--bad".into()]).is_err());
            assert!(parse_owner_grants_revoke_args(&[
                "og_1".into(),
                "--format".into(),
                "json".into()
            ])
            .is_ok());
            assert!(parse_owner_grants_clear_args(&["--bad".into()]).is_err());
            assert!(parse_owner_grants_clear_args(&["feishu-pos".into(), "--json".into()]).is_ok());
            assert!(matches!(
                evaluate_pretooluse_hook("{}", &check_url, "wrong_tok"),
                HookOutcome::Deny { .. }
            ));
            // When hook env vars are unset, handle_im_owner_approval_hook returns Ok(())
            std::env::remove_var(OWNER_APPROVAL_URL_ENV);
            std::env::remove_var(OWNER_APPROVAL_TOKEN_ENV);
            handle_im_owner_approval_hook().expect("unset hook env allows");
        })
        .await;
        result.expect("blocking CLI tests");
    }
}
