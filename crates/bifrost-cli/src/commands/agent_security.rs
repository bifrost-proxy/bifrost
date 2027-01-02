use std::time::Duration;

use colored::Colorize;
use serde_json::{json, Value};

use bifrost_core::{direct_ureq_agent_builder, BifrostError, Result};

use crate::cli::{AgentSecurityCommands, AgentSecurityConfigureMode};

const DEFAULT_PROVIDER_ID: &str = "feishu-main";
const MIN_TTL_SECONDS: u64 = 60;
const MAX_TTL_SECONDS: u64 = 3600;

fn security_url(host: &str, port: u16) -> String {
    super::client::api_url_with_host(host, port, "/im-gateway/manager/security")
}

fn security_get_url(host: &str, port: u16, provider_id: &str) -> String {
    format!(
        "{}?providerId={}",
        security_url(host, port),
        urlencoding::encode(provider_id)
    )
}

fn build_http_agent() -> bifrost_core::admin_http::Agent {
    direct_ureq_agent_builder()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(30))
        .build()
}

fn parse_security_response(
    result: std::result::Result<
        bifrost_core::admin_http::Response,
        bifrost_core::admin_http::Error,
    >,
    provider_id: &str,
    context: &str,
) -> Result<Value> {
    match result {
        Ok(resp) => resp
            .into_json()
            .map_err(|e| BifrostError::Parse(format!("{context}: parse response JSON: {e}"))),
        Err(bifrost_core::admin_http::Error::Status(code, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let detail = serde_json::from_str::<Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .or_else(|| v.get("message"))
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(body);
            let hint = match code {
                403 => format!(
                    " Hint: ensure provider '{provider_id}' is a connected Feishu/Weixin Manager with security_mode=strict_application (e.g. `bifrost im provider update {provider_id} --security-mode strict_application`) and you are running as the trusted local admin."
                ),
                409 => " Hint: permissions or pending requests changed concurrently; re-run `status`/`pending` to inspect the latest version before retrying.".to_string(),
                _ => String::new(),
            };
            Err(BifrostError::Config(format!(
                "{context} failed (HTTP {code}): {detail}{hint}"
            )))
        }
        Err(e) => Err(BifrostError::Network(format!("{context}: {e}"))),
    }
}

pub(crate) fn fetch_security_snapshot(host: &str, port: u16, provider_id: &str) -> Result<Value> {
    let provider_id = normalize_provider_id(provider_id)?;
    let url = security_get_url(host, port, &provider_id);
    let agent = build_http_agent();
    let resp = super::client::authenticated_request(&agent, "GET", &url)
        .set("Cache-Control", "no-store")
        .call();
    parse_security_response(resp, &provider_id, "manager security status")
}

pub(crate) fn post_security_change(
    host: &str,
    port: u16,
    provider_id: &str,
    version: Option<&str>,
    mut change: serde_json::Map<String, Value>,
    context: &str,
) -> Result<Value> {
    let provider_id = normalize_provider_id(provider_id)?;
    let resolved_version = match version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.to_string(),
        None => {
            let snapshot = fetch_security_snapshot(host, port, &provider_id)?;
            snapshot["version"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    BifrostError::Parse(
                        "manager security snapshot missing required 'version' field".to_string(),
                    )
                })?
                .to_string()
        }
    };
    change.insert("providerId".to_string(), json!(provider_id));
    change.insert("version".to_string(), json!(resolved_version));

    let url = security_url(host, port);
    let agent = build_http_agent();
    let resp = super::client::authenticated_request(&agent, "POST", &url)
        .set("Content-Type", "application/json")
        .send_string(&Value::Object(change).to_string());
    parse_security_response(resp, &provider_id, context)
}

fn normalize_provider_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BifrostError::Config("provider ID is required".to_string()));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_project_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 48
        && trimmed
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(BifrostError::Config(format!(
            "invalid --project '{name}': must start with a lowercase ASCII letter, contain only lowercase letters, digits, or '-', and be at most 48 characters"
        )));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn validate_ttl_seconds(ttl: u64) -> Result<u64> {
    if !(MIN_TTL_SECONDS..=MAX_TTL_SECONDS).contains(&ttl) {
        return Err(BifrostError::Config(format!(
            "invalid --ttl {ttl}: must be between {MIN_TTL_SECONDS} and {MAX_TTL_SECONDS} seconds"
        )));
    }
    Ok(ttl)
}

pub(crate) fn build_configure_change_body(
    mode: AgentSecurityConfigureMode,
    project: Option<&str>,
    ttl_seconds: Option<u64>,
) -> Result<serde_json::Map<String, Value>> {
    let mut body = serde_json::Map::new();
    body.insert("op".to_string(), json!("configure"));
    match mode {
        AgentSecurityConfigureMode::Application => {
            if project.is_some() {
                return Err(BifrostError::Config(
                    "--project is only valid when configuring 'development' mode".to_string(),
                ));
            }
            if ttl_seconds.is_some() {
                return Err(BifrostError::Config(
                    "--ttl is only valid when configuring 'development' or 'management' mode"
                        .to_string(),
                ));
            }
            body.insert("mode".to_string(), json!("application"));
        }
        AgentSecurityConfigureMode::Development => {
            let project = project.ok_or_else(|| {
                BifrostError::Config(
                    "--project <NAME> is required for 'development' mode".to_string(),
                )
            })?;
            let project = validate_project_name(project)?;
            let ttl = ttl_seconds.ok_or_else(|| {
                BifrostError::Config(
                    "--ttl <SECONDS> (60..=3600) is required for 'development' mode".to_string(),
                )
            })?;
            let ttl = validate_ttl_seconds(ttl)?;
            body.insert("mode".to_string(), json!("development"));
            body.insert("project".to_string(), json!(project));
            body.insert("ttlSeconds".to_string(), json!(ttl));
        }
        AgentSecurityConfigureMode::Management => {
            if project.is_some() {
                return Err(BifrostError::Config(
                    "--project is not valid for 'management' mode".to_string(),
                ));
            }
            let ttl = ttl_seconds.ok_or_else(|| {
                BifrostError::Config(
                    "--ttl <SECONDS> (60..=3600) is required for 'management' mode".to_string(),
                )
            })?;
            let ttl = validate_ttl_seconds(ttl)?;
            body.insert("mode".to_string(), json!("management"));
            body.insert("ttlSeconds".to_string(), json!(ttl));
        }
    }
    Ok(body)
}

pub fn handle_agent_security_command(
    host: &str,
    port: u16,
    action: AgentSecurityCommands,
) -> Result<()> {
    match action {
        AgentSecurityCommands::Status { provider, json } => {
            let snapshot = fetch_security_snapshot(host, port, &provider)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                print_security_snapshot(&snapshot);
            }
            Ok(())
        }
        AgentSecurityCommands::Configure {
            mode,
            provider,
            project,
            ttl,
            version,
            json,
        } => {
            let body = build_configure_change_body(mode, project.as_deref(), ttl)?;
            let snapshot = post_security_change(
                host,
                port,
                &provider,
                version.as_deref(),
                body,
                "manager security configure",
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                println!(
                    "{} Updated Manager security permissions for '{}'.",
                    "✓".bright_green(),
                    provider
                );
                print_security_snapshot(&snapshot);
            }
            Ok(())
        }
        AgentSecurityCommands::Bind {
            pairing_id,
            provider,
            version,
            json,
        } => {
            let id = pairing_id.trim();
            if id.is_empty() {
                return Err(BifrostError::Config("pairing ID is required".to_string()));
            }
            let mut body = serde_json::Map::new();
            body.insert("op".to_string(), json!("bind"));
            body.insert("id".to_string(), json!(id));
            let snapshot = post_security_change(
                host,
                port,
                &provider,
                version.as_deref(),
                body,
                "manager security bind",
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                println!(
                    "{} Confirmed Owner DM binding '{}' for provider '{}'.",
                    "✓".bright_green(),
                    id,
                    provider
                );
                print_security_snapshot(&snapshot);
            }
            Ok(())
        }
        AgentSecurityCommands::Revoke {
            provider,
            version,
            json,
        } => {
            let mut body = serde_json::Map::new();
            body.insert("op".to_string(), json!("revoke"));
            let snapshot = post_security_change(
                host,
                port,
                &provider,
                version.as_deref(),
                body,
                "manager security revoke",
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                println!(
                    "{} Revoked Manager permissions for '{}' (restored to application mode).",
                    "✓".bright_green(),
                    provider
                );
                print_security_snapshot(&snapshot);
            }
            Ok(())
        }
        AgentSecurityCommands::Pending { provider, json } => {
            let snapshot = fetch_security_snapshot(host, port, &provider)?;
            if json {
                let out = json!({
                    "providerId": snapshot["providerId"],
                    "version": snapshot["version"],
                    "serverTime": snapshot["serverTime"],
                    "pending": snapshot["pending"],
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                print_pending_approvals(&snapshot);
            }
            Ok(())
        }
        AgentSecurityCommands::Approve {
            approval_id,
            provider,
            version,
            json,
        } => {
            let id = approval_id.trim();
            if id.is_empty() {
                return Err(BifrostError::Config("approval ID is required".to_string()));
            }
            let mut body = serde_json::Map::new();
            body.insert("op".to_string(), json!("approve"));
            body.insert("id".to_string(), json!(id));
            let snapshot = post_security_change(
                host,
                port,
                &provider,
                version.as_deref(),
                body,
                "manager security approve",
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                println!(
                    "{} Approved and executed pending action '{}' on provider '{}'.",
                    "✓".bright_green(),
                    id,
                    provider
                );
                print_pending_approvals(&snapshot);
            }
            Ok(())
        }
        AgentSecurityCommands::Reject {
            approval_id,
            provider,
            version,
            json,
        } => {
            let id = approval_id.trim();
            if id.is_empty() {
                return Err(BifrostError::Config("approval ID is required".to_string()));
            }
            let mut body = serde_json::Map::new();
            body.insert("op".to_string(), json!("reject"));
            body.insert("id".to_string(), json!(id));
            let snapshot = post_security_change(
                host,
                port,
                &provider,
                version.as_deref(),
                body,
                "manager security reject",
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                println!(
                    "{} Rejected pending action '{}' on provider '{}'.",
                    "✓".bright_green(),
                    id,
                    provider
                );
                print_pending_approvals(&snapshot);
            }
            Ok(())
        }
        AgentSecurityCommands::Audit {
            provider,
            limit,
            json,
        } => {
            let snapshot = fetch_security_snapshot(host, port, &provider)?;
            let records = slice_audit_records(&snapshot, limit);
            if json {
                let out = json!({
                    "providerId": snapshot["providerId"],
                    "version": snapshot["version"],
                    "audit": records,
                });
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                print_audit_records(
                    snapshot["providerId"].as_str().unwrap_or(&provider),
                    &records,
                );
            }
            Ok(())
        }
    }
}

/// Parses `bifrost im security <subcommand> ...` arguments into `AgentSecurityCommands`
/// so both `bifrost agent security` and `bifrost im security` share the exact same behavior.
pub(crate) fn parse_im_security_args(args: &[String]) -> Result<AgentSecurityCommands> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(BifrostError::Config(
            "Usage: bifrost im security <status|configure|bind|revoke|pending|approve|reject|audit> [OPTIONS]"
                .to_string(),
        ));
    };
    let rest = &args[1..];
    match sub {
        "status" => {
            let mut provider = DEFAULT_PROVIDER_ID.to_string();
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--provider" => {
                        i += 1;
                        provider = require_value(rest, i, "--provider")?;
                    }
                    "--json" => json = true,
                    other if !other.starts_with('-') => provider = other.to_string(),
                    other => {
                        return Err(BifrostError::Config(format!(
                            "unknown option for security status: {other}"
                        )))
                    }
                }
                i += 1;
            }
            Ok(AgentSecurityCommands::Status { provider, json })
        }
        "configure" => {
            let mut mode: Option<AgentSecurityConfigureMode> = None;
            let mut provider = DEFAULT_PROVIDER_ID.to_string();
            let mut project: Option<String> = None;
            let mut ttl: Option<u64> = None;
            let mut version: Option<String> = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--provider" => {
                        i += 1;
                        provider = require_value(rest, i, "--provider")?;
                    }
                    "--mode" => {
                        i += 1;
                        mode = Some(parse_configure_mode(&require_value(rest, i, "--mode")?)?);
                    }
                    "--project" => {
                        i += 1;
                        project = Some(require_value(rest, i, "--project")?);
                    }
                    "--ttl" | "--ttl-seconds" => {
                        i += 1;
                        let raw = require_value(rest, i, "--ttl")?;
                        let parsed = raw.parse::<u64>().map_err(|_| {
                            BifrostError::Config(format!(
                                "invalid --ttl '{raw}': expected integer seconds (60..=3600)"
                            ))
                        })?;
                        ttl = Some(parsed);
                    }
                    "--version" => {
                        i += 1;
                        version = Some(require_value(rest, i, "--version")?);
                    }
                    "--json" => json = true,
                    other if !other.starts_with('-') && mode.is_none() => {
                        mode = Some(parse_configure_mode(other)?);
                    }
                    other => {
                        return Err(BifrostError::Config(format!(
                            "unknown argument for security configure: {other}"
                        )))
                    }
                }
                i += 1;
            }
            let mode = mode.ok_or_else(|| {
                BifrostError::Config(
                    "mode is required: application, development, or management".to_string(),
                )
            })?;
            Ok(AgentSecurityCommands::Configure {
                mode,
                provider,
                project,
                ttl,
                version,
                json,
            })
        }
        "bind" => {
            let (id, provider, version, json) = parse_id_action_args(rest, "bind", "pairing ID")?;
            Ok(AgentSecurityCommands::Bind {
                pairing_id: id,
                provider,
                version,
                json,
            })
        }
        "revoke" => {
            let mut provider = DEFAULT_PROVIDER_ID.to_string();
            let mut version: Option<String> = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--provider" => {
                        i += 1;
                        provider = require_value(rest, i, "--provider")?;
                    }
                    "--version" => {
                        i += 1;
                        version = Some(require_value(rest, i, "--version")?);
                    }
                    "--json" => json = true,
                    other if !other.starts_with('-') => provider = other.to_string(),
                    other => {
                        return Err(BifrostError::Config(format!(
                            "unknown option for security revoke: {other}"
                        )))
                    }
                }
                i += 1;
            }
            Ok(AgentSecurityCommands::Revoke {
                provider,
                version,
                json,
            })
        }
        "pending" => {
            let mut provider = DEFAULT_PROVIDER_ID.to_string();
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--provider" => {
                        i += 1;
                        provider = require_value(rest, i, "--provider")?;
                    }
                    "--json" => json = true,
                    other if !other.starts_with('-') => provider = other.to_string(),
                    other => {
                        return Err(BifrostError::Config(format!(
                            "unknown option for security pending: {other}"
                        )))
                    }
                }
                i += 1;
            }
            Ok(AgentSecurityCommands::Pending { provider, json })
        }
        "approve" => {
            let (id, provider, version, json) =
                parse_id_action_args(rest, "approve", "approval ID")?;
            Ok(AgentSecurityCommands::Approve {
                approval_id: id,
                provider,
                version,
                json,
            })
        }
        "reject" => {
            let (id, provider, version, json) =
                parse_id_action_args(rest, "reject", "approval ID")?;
            Ok(AgentSecurityCommands::Reject {
                approval_id: id,
                provider,
                version,
                json,
            })
        }
        "audit" => {
            let mut provider = DEFAULT_PROVIDER_ID.to_string();
            let mut limit: Option<usize> = None;
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--provider" => {
                        i += 1;
                        provider = require_value(rest, i, "--provider")?;
                    }
                    "--limit" => {
                        i += 1;
                        let raw = require_value(rest, i, "--limit")?;
                        let n = raw.parse::<usize>().map_err(|_| {
                            BifrostError::Config(format!(
                                "invalid --limit '{raw}': expected positive integer"
                            ))
                        })?;
                        limit = Some(n);
                    }
                    "--json" => json = true,
                    other if !other.starts_with('-') => provider = other.to_string(),
                    other => {
                        return Err(BifrostError::Config(format!(
                            "unknown option for security audit: {other}"
                        )))
                    }
                }
                i += 1;
            }
            Ok(AgentSecurityCommands::Audit {
                provider,
                limit,
                json,
            })
        }
        other => Err(BifrostError::Config(format!(
            "unknown security subcommand '{other}': expected one of status, configure, bind, revoke, pending, approve, reject, audit"
        ))),
    }
}

pub(crate) fn handle_im_security_command(host: &str, port: u16, args: &[String]) -> Result<()> {
    let parsed = parse_im_security_args(args)?;
    handle_agent_security_command(host, port, parsed)
}

fn require_value(args: &[String], index: usize, flag: &str) -> Result<String> {
    args.get(index)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| BifrostError::Config(format!("{flag} requires a value")))
}

fn parse_configure_mode(raw: &str) -> Result<AgentSecurityConfigureMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "application" | "app" => Ok(AgentSecurityConfigureMode::Application),
        "development" | "dev" => Ok(AgentSecurityConfigureMode::Development),
        "management" | "manage" => Ok(AgentSecurityConfigureMode::Management),
        _ => Err(BifrostError::Config(format!(
            "invalid security mode '{raw}': expected 'application', 'development', or 'management'"
        ))),
    }
}

fn parse_id_action_args(
    args: &[String],
    action: &str,
    id_label: &str,
) -> Result<(String, String, Option<String>, bool)> {
    let mut id = String::new();
    let mut provider = DEFAULT_PROVIDER_ID.to_string();
    let mut version: Option<String> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                i += 1;
                provider = require_value(args, i, "--provider")?;
            }
            "--id" => {
                i += 1;
                id = require_value(args, i, "--id")?;
            }
            "--version" => {
                i += 1;
                version = Some(require_value(args, i, "--version")?);
            }
            "--json" => json = true,
            other if !other.starts_with('-') && id.is_empty() => {
                id = other.trim().to_string();
            }
            other => {
                return Err(BifrostError::Config(format!(
                    "unknown argument for security {action}: {other}"
                )));
            }
        }
        i += 1;
    }
    if id.is_empty() {
        return Err(BifrostError::Config(format!(
            "{id_label} is required: bifrost agent security {action} <ID> --provider <PROVIDER_ID>"
        )));
    }
    Ok((id, provider, version, json))
}

fn slice_audit_records(snapshot: &Value, limit: Option<usize>) -> Vec<Value> {
    let entries = snapshot["audit"].as_array().cloned().unwrap_or_default();
    match limit {
        Some(n) => entries.into_iter().take(n).collect(),
        None => entries,
    }
}

fn format_ts_ms(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| ms.to_string())
}

fn format_remaining(now_ms: u64, expires_at_ms: u64) -> String {
    if expires_at_ms <= now_ms {
        return "expired".to_string();
    }
    let secs = (expires_at_ms - now_ms) / 1000;
    let mins = secs / 60;
    let rem = secs % 60;
    if mins > 0 {
        format!("{mins}m {rem}s")
    } else {
        format!("{rem}s")
    }
}

fn print_security_snapshot(snapshot: &Value) {
    let provider_id = snapshot["providerId"].as_str().unwrap_or("-");
    let channel = snapshot["channel"].as_str().unwrap_or("-");
    let mode = snapshot["mode"].as_str().unwrap_or("application");
    let effective = snapshot["effective"].as_bool().unwrap_or(false);
    let verified = snapshot["verified"].as_bool().unwrap_or(false);
    let owner = snapshot["owner"].as_str().unwrap_or("-");
    let version = snapshot["version"].as_str().unwrap_or("-");
    let server_time = snapshot["serverTime"].as_u64().unwrap_or(0);

    let mode_colored = match mode {
        "management" => mode.bright_red().bold().to_string(),
        "development" => mode.bright_yellow().bold().to_string(),
        _ => mode.bright_green().to_string(),
    };
    let effective_colored = if effective {
        "active".bright_green().to_string()
    } else {
        "inactive".dimmed().to_string()
    };

    println!(
        "{} Manager Security: {} ({})",
        "●".bright_cyan(),
        provider_id.bright_white().bold(),
        channel
    );
    println!("  Mode:          {}", mode_colored);
    println!("  Effective:     {}", effective_colored);
    println!("  Owner:         {}", owner);
    println!(
        "  Owner Bound:   {}",
        if verified {
            "yes".bright_green().to_string()
        } else {
            "no".dimmed().to_string()
        }
    );
    if let Some(project) = snapshot["project"].as_str() {
        println!("  Project:       {}", project.bright_white());
    }
    if let Some(expires_at) = snapshot["expiresAt"].as_u64() {
        println!(
            "  Expires At:    {} (remaining: {})",
            format_ts_ms(expires_at),
            format_remaining(server_time, expires_at)
        );
    }
    println!("  Version:       {}", version.dimmed());

    let sandbox_available = snapshot["sandbox"]["available"].as_bool().unwrap_or(false);
    let sandbox_engine = snapshot["sandbox"]["engine"].as_str().unwrap_or("-");
    let sandbox_detail = snapshot["sandbox"]["detail"].as_str().unwrap_or("-");
    println!(
        "  Sandbox:       {} (engine: {})",
        if sandbox_available {
            "available".bright_green().to_string()
        } else {
            "unavailable".bright_yellow().to_string()
        },
        sandbox_engine
    );
    println!("  Detail:        {}", sandbox_detail.dimmed());

    if let Some(pairing) = snapshot["pairing"].as_object() {
        let pid = pairing.get("id").and_then(Value::as_str).unwrap_or("-");
        let exp = pairing
            .get("expiresAt")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        println!(
            "  {} Pending Owner Pairing: {} (expires: {}, run: `bifrost agent security bind {} --provider {}`)",
            "!".bright_yellow().bold(),
            pid.bright_white().bold(),
            format_ts_ms(exp),
            pid,
            provider_id
        );
    }

    let pending_count = snapshot["pending"].as_array().map(Vec::len).unwrap_or(0);
    println!("  Pending Ops:   {}", pending_count);
    if pending_count > 0 {
        print_pending_approvals(snapshot);
    }
}

fn print_pending_approvals(snapshot: &Value) {
    let provider_id = snapshot["providerId"].as_str().unwrap_or("-");
    let server_time = snapshot["serverTime"].as_u64().unwrap_or(0);
    let empty = vec![];
    let pending = snapshot["pending"].as_array().unwrap_or(&empty);
    if pending.is_empty() {
        println!(
            "{}",
            format!("No pending approvals for provider '{provider_id}'.").dimmed()
        );
        return;
    }

    println!(
        "{:<18} {:<12} {:<16} {:<20} {:<14} {}",
        "ID".bold(),
        "ACTION".bold(),
        "RESOURCE".bold(),
        "PARAMETERS".bold(),
        "EXPIRES".bold(),
        "RISK".bold()
    );
    println!("{}", "─".repeat(96));
    for item in pending {
        let id = item["id"].as_str().unwrap_or("-");
        let action = item["action"].as_str().unwrap_or("-");
        let resource = item["resource"].as_str().unwrap_or("-");
        let params = item["parameters"].as_str().unwrap_or("-");
        let risk = item["risk"].as_str().unwrap_or("-");
        let exp = item["expiresAt"]
            .as_u64()
            .map(|ms| format_remaining(server_time, ms))
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{:<18} {:<12} {:<16} {:<20} {:<14} {}",
            id, action, resource, params, exp, risk
        );
    }
}

fn print_audit_records(provider_id: &str, records: &[Value]) {
    if records.is_empty() {
        println!(
            "{}",
            format!("No security audit records for provider '{provider_id}'.").dimmed()
        );
        return;
    }
    println!(
        "{:<20} {:<18} {:<14} {:<18} {}",
        "TIME".bold(),
        "SUBJECT".bold(),
        "ACTION".bold(),
        "RESOURCE".bold(),
        "OUTCOME".bold()
    );
    println!("{}", "─".repeat(86));
    for entry in records {
        let time = entry["at"]
            .as_u64()
            .map(format_ts_ms)
            .unwrap_or_else(|| "-".to_string());
        let subject = entry["subject"].as_str().unwrap_or("-");
        let action = entry["action"].as_str().unwrap_or("-");
        let resource = entry["resource"].as_str().unwrap_or("-");
        let outcome = entry["outcome"].as_str().unwrap_or("-");
        println!(
            "{:<20} {:<18} {:<14} {:<18} {}",
            time, subject, action, resource, outcome
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{CommandFactory, Parser};
    use wiremock::matchers::{body_json, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn mock_host_port(server: &MockServer) -> (String, u16) {
        let uri = server.uri();
        let rest = uri.strip_prefix("http://").expect("http wiremock");
        let (host, port) = rest.split_once(':').expect("host:port");
        (host.to_string(), port.parse().expect("port"))
    }

    fn sample_snapshot(version: &str, mode: &str) -> Value {
        json!({
            "version": version,
            "providerId": "feishu-main",
            "channel": "feishu",
            "effective": mode != "application",
            "serverTime": 1_700_000_000_000u64,
            "verified": mode == "management",
            "pairing": null,
            "mode": mode,
            "project": if mode == "development" { json!("demo-app") } else { Value::Null },
            "owner": "Owner · abcdef1234",
            "expiresAt": if mode == "application" { Value::Null } else { json!(1_700_000_900_000u64) },
            "sandbox": {
                "available": true,
                "engine": if mode == "development" { "codex" } else { "host" },
                "detail": "ok"
            },
            "pending": [
                {
                    "id": "stop_1",
                    "subject": "Owner · abcdef1234",
                    "action": "stop_task",
                    "resource": "wt_demo",
                    "parameters": "taskId=wt_demo",
                    "risk": "stop local worker",
                    "expiresAt": 1_700_000_120_000u64
                }
            ],
            "audit": [
                {
                    "at": 1_700_000_000_000u64,
                    "subject": "Owner · abcdef1234",
                    "action": "configure",
                    "resource": "授权",
                    "outcome": mode
                },
                {
                    "at": 1_699_999_900_000u64,
                    "subject": "Owner · abcdef1234",
                    "action": "revoke",
                    "resource": "授权",
                    "outcome": "revoked"
                }
            ]
        })
    }

    #[test]
    fn configure_body_validation_rules() {
        let app = build_configure_change_body(AgentSecurityConfigureMode::Application, None, None)
            .expect("application");
        assert_eq!(
            Value::Object(app),
            json!({"op": "configure", "mode": "application"})
        );

        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Application,
            Some("demo"),
            None
        )
        .is_err());
        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Application,
            None,
            Some(120)
        )
        .is_err());

        let dev = build_configure_change_body(
            AgentSecurityConfigureMode::Development,
            Some("demo-app-1"),
            Some(600),
        )
        .expect("development");
        assert_eq!(
            Value::Object(dev),
            json!({"op": "configure", "mode": "development", "project": "demo-app-1", "ttlSeconds": 600})
        );
        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Development,
            None,
            Some(600)
        )
        .is_err());
        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Development,
            Some("../bad"),
            Some(600)
        )
        .is_err());
        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Development,
            Some("BadUpper"),
            Some(600)
        )
        .is_err());
        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Development,
            Some("demo"),
            Some(30)
        )
        .is_err());
        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Development,
            Some("demo"),
            Some(7200)
        )
        .is_err());

        let mgmt =
            build_configure_change_body(AgentSecurityConfigureMode::Management, None, Some(300))
                .expect("management");
        assert_eq!(
            Value::Object(mgmt),
            json!({"op": "configure", "mode": "management", "ttlSeconds": 300})
        );
        assert!(build_configure_change_body(
            AgentSecurityConfigureMode::Management,
            Some("demo"),
            Some(300)
        )
        .is_err());
        assert!(
            build_configure_change_body(AgentSecurityConfigureMode::Management, None, None)
                .is_err()
        );
    }

    #[test]
    fn clap_parses_all_agent_security_subcommands() {
        crate::cli::Cli::command().debug_assert();
        let cli = crate::cli::Cli::try_parse_from([
            "bifrost",
            "agent",
            "security",
            "configure",
            "development",
            "--provider",
            "feishu-sec",
            "--project",
            "sandbox-1",
            "--ttl",
            "900",
            "--json",
        ])
        .expect("parse configure development");
        match cli.command {
            Some(crate::cli::Commands::Agent {
                action:
                    crate::cli::AgentCommands::Security {
                        action:
                            AgentSecurityCommands::Configure {
                                mode,
                                provider,
                                project,
                                ttl,
                                version,
                                json,
                            },
                    },
            }) => {
                assert_eq!(mode, AgentSecurityConfigureMode::Development);
                assert_eq!(provider, "feishu-sec");
                assert_eq!(project.as_deref(), Some("sandbox-1"));
                assert_eq!(ttl, Some(900));
                assert!(version.is_none());
                assert!(json);
            }
            _ => panic!("unexpected parsed command"),
        }

        let bind_cli = crate::cli::Cli::try_parse_from([
            "bifrost",
            "agent",
            "security",
            "bind",
            "pair_123",
            "--provider",
            "feishu-sec",
        ])
        .expect("parse bind");
        assert!(matches!(
            bind_cli.command,
            Some(crate::cli::Commands::Agent {
                action: crate::cli::AgentCommands::Security {
                    action: AgentSecurityCommands::Bind { .. }
                }
            })
        ));

        let audit_cli = crate::cli::Cli::try_parse_from([
            "bifrost",
            "agent",
            "security",
            "audit",
            "--provider",
            "feishu-sec",
            "--limit",
            "10",
            "--json",
        ])
        .expect("parse audit");
        assert!(matches!(
            audit_cli.command,
            Some(crate::cli::Commands::Agent {
                action: crate::cli::AgentCommands::Security {
                    action: AgentSecurityCommands::Audit {
                        limit: Some(10),
                        json: true,
                        ..
                    }
                }
            })
        ));
    }

    #[test]
    fn parse_im_security_args_matches_all_subcommands() {
        assert!(matches!(
            parse_im_security_args(&["status".into(), "--provider".into(), "p1".into(), "--json".into()]).unwrap(),
            AgentSecurityCommands::Status { provider, json: true } if provider == "p1"
        ));
        assert!(matches!(
            parse_im_security_args(&[
                "configure".into(),
                "management".into(),
                "--provider".into(),
                "p1".into(),
                "--ttl".into(),
                "600".into(),
            ])
            .unwrap(),
            AgentSecurityCommands::Configure {
                mode: AgentSecurityConfigureMode::Management,
                provider,
                ttl: Some(600),
                ..
            } if provider == "p1"
        ));
        assert!(matches!(
            parse_im_security_args(&["bind".into(), "pair_1".into(), "--provider".into(), "p1".into()]).unwrap(),
            AgentSecurityCommands::Bind { pairing_id, provider, .. } if pairing_id == "pair_1" && provider == "p1"
        ));
        assert!(matches!(
            parse_im_security_args(&["revoke".into(), "--provider".into(), "p1".into()]).unwrap(),
            AgentSecurityCommands::Revoke { provider, .. } if provider == "p1"
        ));
        assert!(matches!(
            parse_im_security_args(&["pending".into(), "--provider".into(), "p1".into()]).unwrap(),
            AgentSecurityCommands::Pending { provider, .. } if provider == "p1"
        ));
        assert!(matches!(
            parse_im_security_args(&["approve".into(), "stop_1".into(), "--provider".into(), "p1".into()]).unwrap(),
            AgentSecurityCommands::Approve { approval_id, provider, .. } if approval_id == "stop_1" && provider == "p1"
        ));
        assert!(matches!(
            parse_im_security_args(&["reject".into(), "stop_2".into(), "--provider".into(), "p1".into()]).unwrap(),
            AgentSecurityCommands::Reject { approval_id, provider, .. } if approval_id == "stop_2" && provider == "p1"
        ));
        assert!(matches!(
            parse_im_security_args(&["audit".into(), "--provider".into(), "p1".into(), "--limit".into(), "5".into()]).unwrap(),
            AgentSecurityCommands::Audit { provider, limit: Some(5), .. } if provider == "p1"
        ));
        assert!(parse_im_security_args(&[]).is_err());
        assert!(parse_im_security_args(&["bogus".into()]).is_err());
        assert!(parse_im_security_args(&["approve".into()]).is_err());
    }

    #[test]
    fn http_security_workflow_calls_expected_endpoints() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let server = rt.block_on(MockServer::start());
        let (host, port) = mock_host_port(&server);

        rt.block_on(async {
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(query_param("providerId", "feishu-main"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v1", "application")),
                )
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(body_json(json!({
                    "providerId": "feishu-main",
                    "version": "v1",
                    "op": "configure",
                    "mode": "management",
                    "ttlSeconds": 600
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v2", "management")),
                )
                .expect(1)
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(body_json(json!({
                    "providerId": "feishu-main",
                    "version": "v2",
                    "op": "bind",
                    "id": "pair_abc"
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v3", "management")),
                )
                .expect(1)
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(body_json(json!({
                    "providerId": "feishu-main",
                    "version": "v3",
                    "op": "approve",
                    "id": "stop_1"
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v4", "management")),
                )
                .expect(1)
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(body_json(json!({
                    "providerId": "feishu-main",
                    "version": "v4",
                    "op": "reject",
                    "id": "stop_2"
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v5", "management")),
                )
                .expect(1)
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(body_json(json!({
                    "providerId": "feishu-main",
                    "version": "v5",
                    "op": "revoke"
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v6", "application")),
                )
                .expect(1)
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(body_json(json!({
                    "providerId": "feishu-main",
                    "version": "v6",
                    "op": "configure",
                    "mode": "development",
                    "project": "demo-app",
                    "ttlSeconds": 600
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v7", "development")),
                )
                .expect(1)
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(body_json(json!({
                    "providerId": "feishu-main",
                    "version": "v7",
                    "op": "configure",
                    "mode": "application"
                })))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v8", "application")),
                )
                .expect(1)
                .mount(&server)
                .await;
        });

        // status + pending + audit
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Status {
                provider: "feishu-main".into(),
                json: true,
            },
        )
        .expect("status");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Pending {
                provider: "feishu-main".into(),
                json: false,
            },
        )
        .expect("pending");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Audit {
                provider: "feishu-main".into(),
                limit: Some(1),
                json: true,
            },
        )
        .expect("audit");

        // configure (auto-fetches v1 via GET)
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Configure {
                mode: AgentSecurityConfigureMode::Management,
                provider: "feishu-main".into(),
                project: None,
                ttl: Some(600),
                version: None,
                json: false,
            },
        )
        .expect("configure management");

        // bind / approve / reject / revoke with explicit versions
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Bind {
                pairing_id: "pair_abc".into(),
                provider: "feishu-main".into(),
                version: Some("v2".into()),
                json: true,
            },
        )
        .expect("bind");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Approve {
                approval_id: "stop_1".into(),
                provider: "feishu-main".into(),
                version: Some("v3".into()),
                json: false,
            },
        )
        .expect("approve");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Reject {
                approval_id: "stop_2".into(),
                provider: "feishu-main".into(),
                version: Some("v4".into()),
                json: true,
            },
        )
        .expect("reject");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Revoke {
                provider: "feishu-main".into(),
                version: Some("v5".into()),
                json: false,
            },
        )
        .expect("revoke");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Configure {
                mode: AgentSecurityConfigureMode::Development,
                provider: "feishu-main".into(),
                project: Some("demo-app".into()),
                ttl: Some(600),
                version: Some("v6".into()),
                json: true,
            },
        )
        .expect("configure development");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Configure {
                mode: AgentSecurityConfigureMode::Application,
                provider: "feishu-main".into(),
                project: None,
                ttl: None,
                version: Some("v7".into()),
                json: false,
            },
        )
        .expect("configure application");

        rt.block_on(server.verify());
    }

    #[test]
    fn http_security_errors_include_actionable_hints() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let server = rt.block_on(MockServer::start());
        let (host, port) = mock_host_port(&server);

        rt.block_on(async {
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(query_param("providerId", "feishu-denied"))
                .respond_with(
                    ResponseTemplate::new(403).set_body_json(json!({"error": "forbidden"})),
                )
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .respond_with(
                    ResponseTemplate::new(409).set_body_json(json!({"error": "stale version"})),
                )
                .mount(&server)
                .await;
        });

        let err_403 = fetch_security_snapshot(&host, port, "feishu-denied")
            .expect_err("403 must return error");
        assert!(err_403.to_string().contains("strict_application"));

        let mut body = serde_json::Map::new();
        body.insert("op".to_string(), json!("revoke"));
        let err_409 = post_security_change(
            &host,
            port,
            "feishu-main",
            Some("stale"),
            body,
            "manager security revoke",
        )
        .expect_err("409 must return error");
        assert!(err_409.to_string().contains("HTTP 409"));
        assert!(err_409.to_string().contains("latest version"));
    }

    #[test]
    fn human_printers_and_time_formatters_cover_pairing_empty_and_expired_states() {
        assert_eq!(format_remaining(2000, 1000), "expired");
        assert_eq!(format_remaining(1000, 31_000), "30s");
        assert_eq!(format_remaining(1000, 126_000), "2m 5s");

        let mut with_pairing = sample_snapshot("v9", "management");
        with_pairing["verified"] = json!(false);
        with_pairing["effective"] = json!(false);
        with_pairing["sandbox"]["available"] = json!(false);
        with_pairing["pairing"] = json!({
            "id": "pair_xyz",
            "expiresAt": 1_700_000_060_000u64
        });
        with_pairing["pending"] = json!([]);
        print_security_snapshot(&with_pairing);
        print_pending_approvals(&with_pairing);
        print_audit_records("feishu-main", &[]);
        print_audit_records(
            "feishu-main",
            with_pairing["audit"].as_array().expect("audit array"),
        );

        let dev_snapshot = sample_snapshot("v10", "development");
        print_security_snapshot(&dev_snapshot);
        assert!(validate_project_name("valid-proj-1").is_ok());
        assert!(validate_project_name("").is_err());
        assert!(validate_ttl_seconds(60).is_ok());
        assert!(validate_ttl_seconds(3600).is_ok());
        assert!(validate_ttl_seconds(59).is_err());
        assert!(normalize_provider_id("   ").is_err());
    }

    #[test]
    fn agent_security_covers_all_output_modes_dispatch_and_parser_errors() {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let server = rt.block_on(MockServer::start());
        let (host, port) = mock_host_port(&server);

        rt.block_on(async {
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(query_param("providerId", "feishu-main"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v1", "management")),
                )
                .mount(&server)
                .await;

            Mock::given(method("GET"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .and(query_param("providerId", "missing-ver"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "providerId": "missing-ver"
                })))
                .mount(&server)
                .await;

            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/manager/security"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(sample_snapshot("v2", "application")),
                )
                .mount(&server)
                .await;
        });

        // Exercise top-level AgentCommands::Security dispatch in commands/agent.rs
        crate::commands::agent::handle_agent_command(
            &host,
            port,
            crate::cli::AgentCommands::Security {
                action: AgentSecurityCommands::Status {
                    provider: "feishu-main".into(),
                    json: false,
                },
            },
        )
        .expect("agent command dispatch");

        // Exercise alternate human/json output branches for every action
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Pending {
                provider: "feishu-main".into(),
                json: true,
            },
        )
        .expect("pending json");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Audit {
                provider: "feishu-main".into(),
                limit: None,
                json: false,
            },
        )
        .expect("audit human");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Bind {
                pairing_id: "pair_1".into(),
                provider: "feishu-main".into(),
                version: Some("v1".into()),
                json: false,
            },
        )
        .expect("bind human");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Approve {
                approval_id: "stop_1".into(),
                provider: "feishu-main".into(),
                version: Some("v1".into()),
                json: true,
            },
        )
        .expect("approve json");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Reject {
                approval_id: "stop_2".into(),
                provider: "feishu-main".into(),
                version: Some("v1".into()),
                json: false,
            },
        )
        .expect("reject human");
        handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Revoke {
                provider: "feishu-main".into(),
                version: Some("v1".into()),
                json: true,
            },
        )
        .expect("revoke json");

        // Error branches: empty IDs & missing version in snapshot
        assert!(handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Bind {
                pairing_id: "  ".into(),
                provider: "feishu-main".into(),
                version: Some("v1".into()),
                json: false,
            }
        )
        .is_err());
        assert!(handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Approve {
                approval_id: "  ".into(),
                provider: "feishu-main".into(),
                version: Some("v1".into()),
                json: false,
            }
        )
        .is_err());
        assert!(handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Reject {
                approval_id: "  ".into(),
                provider: "feishu-main".into(),
                version: Some("v1".into()),
                json: false,
            }
        )
        .is_err());
        assert!(handle_agent_security_command(
            &host,
            port,
            AgentSecurityCommands::Revoke {
                provider: "missing-ver".into(),
                version: None,
                json: false,
            }
        )
        .is_err());

        // parse_im_security_args positional + alias + error paths
        assert!(parse_im_security_args(&["status".into(), "p1".into()]).is_ok());
        assert!(parse_im_security_args(&["status".into(), "--bogus".into()]).is_err());
        assert!(parse_im_security_args(&[
            "configure".into(),
            "--mode".into(),
            "app".into(),
            "--version".into(),
            "v1".into(),
            "--json".into(),
        ])
        .is_ok());
        assert!(parse_im_security_args(&[
            "configure".into(),
            "dev".into(),
            "--project".into(),
            "demo".into(),
            "--ttl-seconds".into(),
            "120".into(),
        ])
        .is_ok());
        assert!(parse_im_security_args(&["configure".into()]).is_err());
        assert!(parse_im_security_args(&["configure".into(), "badmode".into()]).is_err());
        assert!(parse_im_security_args(&[
            "configure".into(),
            "manage".into(),
            "--ttl".into(),
            "notanumber".into(),
        ])
        .is_err());
        assert!(parse_im_security_args(&[
            "configure".into(),
            "application".into(),
            "--unknown".into(),
        ])
        .is_err());
        assert!(parse_im_security_args(&[
            "revoke".into(),
            "p1".into(),
            "--version".into(),
            "v1".into(),
            "--json".into()
        ])
        .is_ok());
        assert!(parse_im_security_args(&["revoke".into(), "--unknown".into()]).is_err());
        assert!(parse_im_security_args(&["pending".into(), "p1".into(), "--json".into()]).is_ok());
        assert!(parse_im_security_args(&["pending".into(), "--unknown".into()]).is_err());
        assert!(parse_im_security_args(&[
            "bind".into(),
            "--id".into(),
            "pair_9".into(),
            "--version".into(),
            "v1".into(),
            "--json".into(),
        ])
        .is_ok());
        assert!(parse_im_security_args(&["bind".into(), "--unknown".into()]).is_err());
        assert!(parse_im_security_args(&["audit".into(), "p1".into(), "--json".into()]).is_ok());
        assert!(parse_im_security_args(&["audit".into(), "--limit".into(), "bad".into()]).is_err());
        assert!(parse_im_security_args(&["audit".into(), "--unknown".into()]).is_err());
        assert!(parse_im_security_args(&["status".into(), "--provider".into()]).is_err());
    }
}
