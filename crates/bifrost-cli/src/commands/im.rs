use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

use colored::Colorize;
use dialoguer::{theme::ColorfulTheme, Select};
use qrcode::{render::unicode, QrCode};
use serde_json::{json, Value};
use tracing::debug;

mod chat_ops;
mod help;
mod message_ops;
mod owner_grants;
mod schedule;

use chat_ops::{
    handle_im_chat, handle_im_history_messages, handle_im_pin, handle_im_provider_scopes,
};
pub(crate) use help::is_im_context_help_request;
use help::print_im_context_help;
use message_ops::{
    handle_im_edit, handle_im_forward, handle_im_media, handle_im_reaction, handle_im_read,
    handle_im_recall,
};
use owner_grants::{handle_im_owner_approval_hook, handle_im_owner_grants};
use schedule::handle_im_schedule;

use bifrost_core::{text::truncate_chars_with_suffix, Result};

#[cfg(test)]
const IM_GATEWAY_API_PREFIX: &str = "/_bifrost/api/im-gateway";
const DEFAULT_IM_PROVIDER_ID: &str = "feishu-main";
const DEFAULT_BUILTIN_RUNNERS_HINT: &str = "codex, traex, Claude Code";

pub fn handle_im_command(host: &str, port: u16, args: &[String]) -> Result<()> {
    if args.is_empty() {
        print_im_help();
        return Ok(());
    }
    if is_im_context_help_request(args) {
        print_im_context_help(args);
        return Ok(());
    }

    match args[0].as_str() {
        "provider" => handle_im_provider(host, port, &args[1..]),
        "target" => handle_im_target(host, port, &args[1..]),
        "send" => handle_im_send(host, port, &args[1..]),
        "recall" => handle_im_recall(host, port, &args[1..]),
        "edit" => handle_im_edit(host, port, &args[1..]),
        "reaction" => handle_im_reaction(host, port, &args[1..]),
        "read" => handle_im_read(host, port, &args[1..]),
        "pin" => handle_im_pin(host, port, &args[1..]),
        "chat" => handle_im_chat(host, port, &args[1..]),
        "media" => handle_im_media(host, port, &args[1..]),
        "forward" => handle_im_forward(host, port, &args[1..]),
        "route" => handle_im_route(host, port, &args[1..]),
        "schedule" => handle_im_schedule(host, port, &args[1..]),
        "owner-grants" => handle_im_owner_grants(host, port, &args[1..]),
        "owner-approval-hook" => handle_im_owner_approval_hook(),
        "security" => super::agent_security::handle_im_security_command(host, port, &args[1..]),
        "history" => handle_im_history(host, port, &args[1..]),
        "messages" => handle_im_messages(host, port, &args[1..]),
        "help" | "--help" | "-h" => {
            print_im_help();
            Ok(())
        }
        other => {
            eprintln!(
                "{} Unknown im subcommand: {}",
                "error:".bright_red().bold(),
                other
            );
            print_im_help();
            Ok(())
        }
    }
}

// ─── Provider ────────────────────────────────────────────────────────────────

fn handle_im_provider(host: &str, port: u16, args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str());
    match sub {
        Some("list") => {
            let url = api_url(host, port, "/providers");
            let resp = http_get(&url)?;
            if args[1..].iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                print_provider_list(&resp);
            }
            Ok(())
        }
        Some("get") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let url = provider_url(host, port, name, "");
            let resp = http_get(&url)?;
            if args[2..].iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                print_provider_detail(&resp);
            }
            Ok(())
        }
        Some("add") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let raw_json = args[2..].iter().any(|a| a == "--json");
            let mut add_args = parse_provider_add_args(name, &args[2..])?;
            if add_args.should_use_feishu_setup() {
                return handle_feishu_provider_setup(host, port, &add_args);
            }
            if add_args.should_use_weixin_setup() {
                return handle_weixin_provider_setup(host, port, &add_args);
            }
            if add_args.should_require_runner() {
                let runner_id =
                    resolve_provider_setup_runner(host, port, add_args.runner.as_deref())?;
                add_args.runner = Some(runner_id);
            }
            let body = add_args.into_create_body();
            let url = api_url(host, port, "/providers");
            let resp = http_post(&url, &body)?;
            if raw_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!(
                    "{} Provider '{}' created.",
                    "✓".bright_green(),
                    resp["id"].as_str().unwrap_or(name)
                );
            }
            Ok(())
        }
        Some("update") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let raw_json = args[2..].iter().any(|a| a == "--json");
            let body = parse_provider_update_args(&args[2..])?;
            let url = provider_url(host, port, name, "");
            let resp = http_patch(&url, &body)?;
            if raw_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!(
                    "{} Provider '{}' updated.",
                    "✓".bright_green(),
                    resp["id"].as_str().unwrap_or(name)
                );
            }
            Ok(())
        }
        Some("enable") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let raw_json = args[2..].iter().any(|a| a == "--json");
            let url = provider_url(host, port, name, "");
            let resp = http_patch(&url, &json!({ "enabled": true }))?;
            if raw_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!("{} Provider '{}' enabled.", "✓".bright_green(), name);
            }
            Ok(())
        }
        Some("disable") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let raw_json = args[2..].iter().any(|a| a == "--json");
            let url = provider_url(host, port, name, "");
            let resp = http_patch(&url, &json!({ "enabled": false }))?;
            if raw_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!("{} Provider '{}' disabled.", "✓".bright_green(), name);
            }
            Ok(())
        }
        Some("delete") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let raw_json = args[2..].iter().any(|a| a == "--json");
            let url = provider_url(host, port, name, "");
            let resp = http_delete(&url)?;
            if raw_json {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                println!("{} Provider '{}' deleted.", "✓".bright_green(), name);
            }
            Ok(())
        }
        Some("status") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let url = provider_url(host, port, name, "/status");
            let resp = http_get(&url)?;
            if args[2..].iter().any(|a| a == "--json") {
                println!("{}", serde_json::to_string_pretty(&resp)?);
            } else {
                print_provider_status(name, &resp);
            }
            Ok(())
        }
        Some("capabilities") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("provider name required".to_string())
            })?;
            let format = args
                .windows(2)
                .find(|pair| pair[0] == "--format")
                .map(|pair| pair[1].as_str())
                .unwrap_or("human");
            if !matches!(format, "human" | "json" | "json-pretty") {
                return Err(bifrost_core::BifrostError::Config(
                    "--format must be one of: human, json, json-pretty".to_string(),
                ));
            }
            let url = provider_url(host, port, name, "/capabilities");
            let resp = http_get(&url)?;
            print_provider_capabilities(&resp, format)?;
            Ok(())
        }
        Some("scopes") => handle_im_provider_scopes(host, port, &args[1..]),
        _ => {
            eprintln!(
                "Usage: bifrost im provider <list|get|add|update|enable|disable|delete|status|capabilities|scopes>"
            );
            Ok(())
        }
    }
}

#[derive(Debug, Clone)]
struct ProviderAddArgs {
    id: String,
    provider_type: Option<String>,
    app_id: Option<String>,
    app_secret: Option<String>,
    display_name: Option<String>,
    enabled: Option<bool>,
    owner_open_id: Option<String>,
    owner_auth_enabled: Option<bool>,
    non_owner_dm_policy: Option<String>,
    event_connection_enabled: Option<bool>,
    runner: Option<String>,
    mode: Option<String>,
    security_mode: Option<String>,
    workspace_allowed_paths: Vec<String>,
    manager_session_scope: Option<String>,
    manager_workspace: Option<String>,
    manager_max_concurrency: Option<usize>,
    chat_max_concurrency: Option<usize>,
    show_worker_progress_card: Option<bool>,
    group_reply_in_thread: Option<bool>,
    work_dir: Option<String>,
    brand: Option<String>,
}

impl ProviderAddArgs {
    fn should_use_feishu_setup(&self) -> bool {
        self.provider_type.as_deref() == Some("feishu")
            && self.app_id.as_deref().is_none_or(str::is_empty)
            && self.app_secret.as_deref().is_none_or(str::is_empty)
    }

    fn should_use_weixin_setup(&self) -> bool {
        matches!(
            self.provider_type.as_deref(),
            Some("weixin") | Some("wechat")
        ) && self.app_id.as_deref().is_none_or(str::is_empty)
            && self.app_secret.as_deref().is_none_or(str::is_empty)
    }

    fn should_require_runner(&self) -> bool {
        matches!(
            self.provider_type.as_deref(),
            Some("feishu") | Some("weixin") | Some("wechat")
        )
    }

    fn into_create_body(self) -> Value {
        let mut body = json!({
            "id": self.id,
        });

        if let Some(value) = self.provider_type {
            body["provider_type"] = json!(value);
        }
        if let Some(value) = self.app_id {
            body["app_id"] = json!(value);
        }
        if let Some(value) = self.app_secret {
            body["app_secret"] = json!(value);
        }
        if let Some(value) = self.display_name {
            body["display_name"] = json!(value);
        }
        if let Some(value) = self.enabled {
            body["enabled"] = json!(value);
        }
        if let Some(value) = self.owner_open_id {
            body["owner_open_id"] = json!(value);
        }
        if let Some(value) = self.owner_auth_enabled {
            body["owner_auth_enabled"] = json!(value);
        }
        if let Some(value) = self.non_owner_dm_policy {
            body["non_owner_dm_policy"] = json!(value);
        }
        if let Some(value) = self.event_connection_enabled {
            body["event_connection_enabled"] = json!(value);
        }
        let mut agent_cfg = serde_json::Map::new();
        if let Some(value) = self.runner {
            agent_cfg.insert("runner".to_string(), json!(value));
        }
        if let Some(value) = self.mode {
            agent_cfg.insert("mode".to_string(), json!(value));
        }
        if let Some(value) = self.security_mode {
            agent_cfg.insert("security_mode".to_string(), json!(value));
        }
        if !self.workspace_allowed_paths.is_empty() {
            agent_cfg.insert(
                "workspace_allowed_paths".to_string(),
                json!(self.workspace_allowed_paths),
            );
        }
        if let Some(value) = self.manager_session_scope {
            agent_cfg.insert("manager_session_scope".to_string(), json!(value));
        }
        if let Some(value) = self.manager_workspace {
            agent_cfg.insert("manager_workspace".to_string(), json!(value));
        }
        if let Some(value) = self.manager_max_concurrency {
            agent_cfg.insert("manager_max_concurrency".to_string(), json!(value));
        }
        if let Some(value) = self.chat_max_concurrency {
            agent_cfg.insert("chat_max_concurrency".to_string(), json!(value));
        }
        if let Some(value) = self.show_worker_progress_card {
            agent_cfg.insert(
                "manager_show_worker_progress_card".to_string(),
                json!(value),
            );
        }
        if let Some(value) = self.group_reply_in_thread {
            agent_cfg.insert("group_reply_in_thread".to_string(), json!(value));
        }
        if let Some(value) = self.work_dir {
            agent_cfg.insert("work_dir".to_string(), json!(value));
        }
        if !agent_cfg.is_empty() {
            body["agent_config"] = Value::Object(agent_cfg);
        }

        body
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunnerChoice {
    id: String,
    adapter: String,
    enabled: bool,
}

fn parse_provider_add_args(name: &str, args: &[String]) -> Result<ProviderAddArgs> {
    let mut parsed = ProviderAddArgs {
        id: name.to_string(),
        provider_type: None,
        app_id: None,
        app_secret: None,
        display_name: None,
        enabled: None,
        owner_open_id: None,
        owner_auth_enabled: None,
        non_owner_dm_policy: None,
        event_connection_enabled: None,
        runner: None,
        mode: None,
        security_mode: None,
        workspace_allowed_paths: Vec::new(),
        manager_session_scope: None,
        manager_workspace: None,
        manager_max_concurrency: None,
        chat_max_concurrency: None,
        show_worker_progress_card: None,
        group_reply_in_thread: None,
        work_dir: None,
        brand: None,
    };

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--type" => {
                i += 1;
                parsed.provider_type = args.get(i).cloned();
            }
            "--app-id" => {
                i += 1;
                parsed.app_id = args.get(i).cloned();
            }
            "--secret" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let resolved = resolve_secret(v)
                        .map_err(|error| bifrost_core::BifrostError::Config(error.to_string()))?;
                    parsed.app_secret = Some(resolved);
                }
            }
            "--base-url" => {
                return Err(bifrost_core::BifrostError::Config(
                    "base_url is managed by system and cannot be set via CLI".to_string(),
                ));
            }
            "--display-name" => {
                i += 1;
                parsed.display_name = args.get(i).cloned();
            }
            "--enabled" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    parsed.enabled = Some(v.parse::<bool>().unwrap_or(true));
                }
            }
            "--enable" => {
                if parsed.enabled == Some(false) {
                    return Err(bifrost_core::BifrostError::Config(
                        "--enable and --disable cannot be used together".to_string(),
                    ));
                }
                parsed.enabled = Some(true);
            }
            "--disable" => {
                if parsed.enabled == Some(true) {
                    return Err(bifrost_core::BifrostError::Config(
                        "--enable and --disable cannot be used together".to_string(),
                    ));
                }
                parsed.enabled = Some(false);
            }
            "--owner-open-id" => {
                i += 1;
                parsed.owner_open_id = args.get(i).cloned();
            }
            "--owner-auth-enabled" | "--owner-auth" => {
                let flag_name = args[i].as_str();
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(format!(
                        "{flag_name} requires a value: true or false"
                    )));
                };
                let flag = v.parse::<bool>().map_err(|_| {
                    bifrost_core::BifrostError::Config(format!(
                        "invalid {flag_name} '{v}': expected true or false"
                    ))
                })?;
                parsed.owner_auth_enabled = Some(flag);
            }
            "--non-owner-dm-policy" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--non-owner-dm-policy requires a value: deny, allow, or create_group"
                            .to_string(),
                    ));
                };
                parsed.non_owner_dm_policy = Some(parse_non_owner_dm_policy_arg(v)?);
            }
            "--enable-long-connection" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    parsed.event_connection_enabled = Some(v.parse::<bool>().unwrap_or(false));
                }
            }
            "--runner" | "--agent-runner" | "--agent-runner-id" => {
                i += 1;
                parsed.runner = args.get(i).cloned();
            }
            "--mode" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let normalized = v.trim().to_ascii_lowercase();
                    if !matches!(normalized.as_str(), "manager" | "direct") {
                        return Err(bifrost_core::BifrostError::Config(format!(
                            "invalid --mode '{v}': must be 'manager' or 'direct'"
                        )));
                    }
                    parsed.mode = Some(normalized);
                }
            }
            "--security-mode" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--security-mode requires a value: owner_manager, workspace_scoped, or strict_application"
                            .to_string(),
                    ));
                };
                parsed.security_mode = Some(parse_security_mode_arg(v)?);
            }
            "--workspace-allowed-path" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--workspace-allowed-path requires an absolute directory path".to_string(),
                    ));
                };
                let clean = parse_workspace_allowed_path_arg(v)?;
                if !parsed.workspace_allowed_paths.contains(&clean) {
                    parsed.workspace_allowed_paths.push(clean);
                }
            }
            "--work-dir" => {
                i += 1;
                parsed.work_dir = args.get(i).cloned();
            }
            "--manager-session-scope" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let normalized = match v.trim().to_ascii_lowercase().as_str() {
                        "unified" => "unified",
                        "per_conversation" | "per-conversation" => "per_conversation",
                        _ => {
                            return Err(bifrost_core::BifrostError::Config(format!(
                                "invalid --manager-session-scope '{v}': must be 'unified' or 'per_conversation'"
                            )));
                        }
                    };
                    parsed.manager_session_scope = Some(normalized.to_string());
                }
            }
            "--manager-workspace" => {
                i += 1;
                parsed.manager_workspace = args.get(i).cloned();
            }
            "--manager-max-concurrency" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let n = v.parse::<usize>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --manager-max-concurrency '{v}': expected positive integer"
                        ))
                    })?;
                    parsed.manager_max_concurrency = Some(n);
                }
            }
            "--chat-max-concurrency" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let n = v.parse::<usize>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --chat-max-concurrency '{v}': expected positive integer"
                        ))
                    })?;
                    parsed.chat_max_concurrency = Some(n);
                }
            }
            "--show-worker-progress-card" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let flag = v.parse::<bool>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --show-worker-progress-card '{v}': expected true or false"
                        ))
                    })?;
                    parsed.show_worker_progress_card = Some(flag);
                }
            }
            "--group-reply-in-thread" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let flag = v.parse::<bool>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --group-reply-in-thread '{v}': expected true or false"
                        ))
                    })?;
                    parsed.group_reply_in_thread = Some(flag);
                }
            }
            "--brand" => {
                i += 1;
                parsed.brand = args.get(i).cloned();
            }
            _ => {}
        }
        i += 1;
    }

    Ok(parsed)
}

fn build_setup_provider_body(
    args: &ProviderAddArgs,
    provider_type: &str,
    runner_id: &str,
) -> Value {
    let mut body = json!({
        "id": args.id,
        "provider_type": provider_type,
        "enabled": args.enabled.unwrap_or(true),
        "event_connection_enabled": args.event_connection_enabled.unwrap_or(true),
        "event_types": ["message.receive"],
        "agent_config": {
            "runner": runner_id,
        },
    });

    if let Some(display_name) = args.display_name.as_deref() {
        body["display_name"] = json!(display_name);
    }
    if let Some(owner_open_id) = args.owner_open_id.as_deref() {
        body["owner_open_id"] = json!(owner_open_id);
    }
    if let Some(owner_auth_enabled) = args.owner_auth_enabled {
        body["owner_auth_enabled"] = json!(owner_auth_enabled);
    }
    if let Some(policy) = args.non_owner_dm_policy.as_deref() {
        body["non_owner_dm_policy"] = json!(policy);
    }
    if let Some(mode) = args.mode.as_deref() {
        body["agent_config"]["mode"] = json!(mode);
    }
    if let Some(security_mode) = args.security_mode.as_deref() {
        body["agent_config"]["security_mode"] = json!(security_mode);
    }
    if !args.workspace_allowed_paths.is_empty() {
        body["agent_config"]["workspace_allowed_paths"] = json!(args.workspace_allowed_paths);
    }
    if let Some(group_reply_in_thread) = args.group_reply_in_thread {
        body["agent_config"]["group_reply_in_thread"] = json!(group_reply_in_thread);
    }
    if let Some(work_dir) = args.work_dir.as_deref() {
        body["agent_config"]["work_dir"] = json!(work_dir);
    }

    body
}

fn handle_feishu_provider_setup(host: &str, port: u16, args: &ProviderAddArgs) -> Result<()> {
    let runner_id = resolve_provider_setup_runner(host, port, args.runner.as_deref())?;
    println!(
        "{} Starting Feishu provider setup for '{}'.",
        "●".bright_cyan(),
        args.id.bright_white().bold()
    );

    let provider_body = build_setup_provider_body(args, "feishu", &runner_id);
    let start_body = json!({
        "brand": args.brand.as_deref().unwrap_or("feishu"),
        "provider": provider_body,
    });
    let start_url = api_url(host, port, "/providers/feishu-setup/start");
    let start = http_post(&start_url, &start_body)?;
    let session_id = required_string(&start, "session_id")?.to_string();
    let verification_url = required_string(&start, "verification_url")?.to_string();
    let mut interval_seconds = setup_poll_interval_seconds(start["interval_seconds"].as_u64(), 5);
    let expires_at = start["expires_at"].as_i64().unwrap_or_default();

    println!("{} Open this URL to continue:", "→".bright_cyan());
    println!("  {}", verification_url.bright_white().bold());
    print_terminal_qr_code(&verification_url);
    println!(
        "{} Waiting for Feishu setup confirmation. Press Ctrl+C to stop waiting.",
        "…".bright_yellow()
    );

    let confirmed = loop {
        thread::sleep(Duration::from_secs(interval_seconds));
        let status_url = api_url(
            host,
            port,
            &format!("/providers/feishu-setup/{}/status", session_id),
        );
        let status = http_get(&status_url)?;
        match status["status"].as_str().unwrap_or("pending") {
            "confirmed" => break status,
            "expired" => {
                return Err(bifrost_core::BifrostError::Config(
                    "Feishu setup session expired before confirmation".to_string(),
                ));
            }
            "pending" => {
                interval_seconds = setup_poll_interval_seconds(
                    status["interval_seconds"].as_u64(),
                    interval_seconds,
                );
                let remaining = setup_remaining_seconds(&status, expires_at);
                if let Some(remaining) = remaining {
                    println!(
                        "{} Still waiting for setup confirmation ({}s remaining).",
                        "…".bright_yellow(),
                        remaining
                    );
                } else {
                    println!(
                        "{}",
                        "… Still waiting for setup confirmation.".bright_yellow()
                    );
                }
            }
            other => {
                return Err(bifrost_core::BifrostError::Config(format!(
                    "unexpected Feishu setup status: {other}"
                )));
            }
        }
    };

    let app_id = confirmed["app_id"].as_str().unwrap_or("-");
    println!(
        "{} Feishu setup confirmed for app {}.",
        "✓".bright_green(),
        app_id.bright_white()
    );

    let provider_id = if let Some(provider_id) = confirmed["provider_id"].as_str() {
        provider_id.to_string()
    } else {
        let create_url = api_url(
            host,
            port,
            &format!("/providers/feishu-setup/{}/provider", session_id),
        );
        let resp = http_post(&create_url, &provider_body)?;
        resp["provider"]["id"]
            .as_str()
            .or_else(|| resp["id"].as_str())
            .unwrap_or(&args.id)
            .to_string()
    };

    let connect_url = provider_url(host, port, &provider_id, "/connect");
    http_post(&connect_url, &json!({}))?;
    println!(
        "{} Provider '{}' created and connected with runner '{}'.",
        "✓".bright_green(),
        provider_id,
        runner_id
    );

    Ok(())
}

fn handle_weixin_provider_setup(host: &str, port: u16, args: &ProviderAddArgs) -> Result<()> {
    let runner_id = resolve_provider_setup_runner(host, port, args.runner.as_deref())?;
    println!(
        "{} Starting Weixin provider setup for '{}'.",
        "●".bright_cyan(),
        args.id.bright_white().bold()
    );

    let provider_body = build_setup_provider_body(args, "weixin", &runner_id);
    let create_url = api_url(host, port, "/providers");
    let resp = http_post(&create_url, &provider_body)?;
    let provider_id = resp["id"].as_str().unwrap_or(&args.id).to_string();

    let start_url = provider_url(host, port, &provider_id, "/weixin-login/start");
    let start = http_post(&start_url, &json!({}))?;
    let scan_url = required_string(&start, "scan_url")?.to_string();
    let expires_in_seconds = start["expires_in_seconds"].as_u64().unwrap_or(120);
    let mut interval_seconds = setup_poll_interval_seconds(start["interval_seconds"].as_u64(), 2);
    let expires_at =
        chrono::Utc::now().timestamp_millis() + (expires_in_seconds as i64).saturating_mul(1000);

    println!("{} Scan this QR code to continue:", "→".bright_cyan());
    print_terminal_qr_code(&scan_url);
    println!(
        "{} Waiting for Weixin QR login confirmation. Press Ctrl+C to stop waiting.",
        "…".bright_yellow()
    );

    loop {
        thread::sleep(Duration::from_secs(interval_seconds));
        let status_url = provider_url(host, port, &provider_id, "/weixin-login/status");
        let status = http_get(&status_url)?;
        match status["status"].as_str().unwrap_or("pending") {
            "confirmed" | "authorized" => break,
            "expired" => {
                return Err(bifrost_core::BifrostError::Config(
                    "Weixin QR login expired before confirmation".to_string(),
                ));
            }
            "pending" | "idle" => {
                interval_seconds = setup_poll_interval_seconds(
                    status["interval_seconds"].as_u64(),
                    interval_seconds,
                );
                if let Some(remaining) = setup_remaining_seconds(&status, expires_at) {
                    println!(
                        "{} Still waiting for QR login confirmation ({}s remaining).",
                        "…".bright_yellow(),
                        remaining
                    );
                } else {
                    println!(
                        "{}",
                        "… Still waiting for QR login confirmation.".bright_yellow()
                    );
                }
            }
            other => {
                return Err(bifrost_core::BifrostError::Config(format!(
                    "unexpected Weixin login status: {other}"
                )));
            }
        }
    }

    let connect_url = provider_url(host, port, &provider_id, "/connect");
    http_post(&connect_url, &json!({}))?;
    println!(
        "{} Provider '{}' created and connected with runner '{}'.",
        "✓".bright_green(),
        provider_id,
        runner_id
    );

    Ok(())
}

fn resolve_provider_setup_runner(
    host: &str,
    port: u16,
    requested_runner: Option<&str>,
) -> Result<String> {
    let runners = load_runner_choices(host, port)?;
    resolve_runner_choice(requested_runner, &runners)
}

fn load_runner_choices(host: &str, port: u16) -> Result<Vec<RunnerChoice>> {
    let url = api_url(host, port, "/chat/config");
    let config = http_get(&url)?;
    Ok(runner_choices_from_config(&config))
}

fn runner_choices_from_config(config: &Value) -> Vec<RunnerChoice> {
    let mut runners: Vec<_> = config
        .get("runners")
        .and_then(|value| value.as_object())
        .into_iter()
        .flat_map(|runners| runners.iter())
        .map(|(id, settings)| RunnerChoice {
            id: id.to_string(),
            adapter: settings["adapter"]
                .as_str()
                .unwrap_or("unknown")
                .to_string(),
            enabled: settings["enabled"].as_bool().unwrap_or(false),
        })
        .collect();
    runners.sort_by(|a, b| a.id.cmp(&b.id));
    runners
}

fn resolve_runner_choice(
    requested_runner: Option<&str>,
    runners: &[RunnerChoice],
) -> Result<String> {
    resolve_runner_choice_with_terminal(requested_runner, runners, io::stdin().is_terminal())
}

fn resolve_runner_choice_with_terminal(
    requested_runner: Option<&str>,
    runners: &[RunnerChoice],
    stdin_is_terminal: bool,
) -> Result<String> {
    let enabled: Vec<_> = runners.iter().filter(|runner| runner.enabled).collect();
    if enabled.is_empty() {
        return Err(bifrost_core::BifrostError::Config(format!(
            "no enabled runners found. Default built-in runners include: {DEFAULT_BUILTIN_RUNNERS_HINT}"
        )));
    }

    if let Some(requested_runner) = requested_runner
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(runner) = find_runner_choice(requested_runner, &enabled) {
            return Ok(runner.id.clone());
        }
        return Err(bifrost_core::BifrostError::Config(format!(
            "unknown or disabled runner '{}'. Available runners: {}. Default built-in runners include: {}",
            requested_runner,
            format_runner_choices(&enabled),
            DEFAULT_BUILTIN_RUNNERS_HINT
        )));
    }

    if !stdin_is_terminal {
        return Err(bifrost_core::BifrostError::Config(format!(
            "--runner is required when stdin is not interactive. Available runners: {}. Default built-in runners include: {}",
            format_runner_choices(&enabled),
            DEFAULT_BUILTIN_RUNNERS_HINT
        )));
    }

    let labels: Vec<_> = enabled
        .iter()
        .map(|runner| format!("{} ({})", runner.id, runner.adapter))
        .collect();
    let selection = Select::with_theme(&ColorfulTheme::default())
        .with_prompt("Select runner")
        .items(&labels)
        .default(0)
        .interact()
        .map_err(|error| {
            bifrost_core::BifrostError::Config(format!(
                "unable to select runner interactively: {error}"
            ))
        })?;
    Ok(enabled[selection].id.clone())
}

fn find_runner_choice<'a>(
    requested_runner: &str,
    runners: &'a [&'a RunnerChoice],
) -> Option<&'a RunnerChoice> {
    runners
        .iter()
        .copied()
        .find(|runner| runner.id == requested_runner)
        .or_else(|| {
            runners
                .iter()
                .copied()
                .find(|runner| runner.id.eq_ignore_ascii_case(requested_runner))
        })
        .or_else(|| match requested_runner.to_ascii_lowercase().as_str() {
            "codex" => runners
                .iter()
                .copied()
                .find(|runner| runner.id.eq_ignore_ascii_case("codex")),
            "traex" | "trae" => runners
                .iter()
                .copied()
                .find(|runner| runner.id.eq_ignore_ascii_case("traex")),
            "claude_code" | "claude-code" | "claude" | "claude code" => {
                runners.iter().copied().find(|runner| {
                    runner.id.eq_ignore_ascii_case("Claude-Code")
                        || runner.id.eq_ignore_ascii_case("Claude Code")
                })
            }
            _ => None,
        })
}

fn format_runner_choices(runners: &[&RunnerChoice]) -> String {
    runners
        .iter()
        .map(|runner| format!("{} ({})", runner.id, runner.adapter))
        .collect::<Vec<_>>()
        .join(", ")
}

fn setup_remaining_seconds(status: &Value, fallback_expires_at: i64) -> Option<i64> {
    let expires_at = status["expires_at"].as_i64().unwrap_or(fallback_expires_at);
    if expires_at <= 0 {
        return None;
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    Some((expires_at - now_ms).max(0) / 1000)
}

fn setup_poll_interval_seconds(value: Option<u64>, default: u64) -> u64 {
    let value = value.unwrap_or(default).min(60);
    if cfg!(test) {
        value
    } else {
        value.max(1)
    }
}

fn print_terminal_qr_code(value: &str) {
    match render_terminal_qr_code(value) {
        Ok(image) => {
            println!();
            println!("{image}");
        }
        Err(error) => {
            println!(
                "{} Failed to render QR code: {}",
                "!".bright_yellow(),
                error
            );
        }
    }
}

fn render_terminal_qr_code(value: &str) -> std::result::Result<String, qrcode::types::QrError> {
    let code = QrCode::new(value.as_bytes())?;
    Ok(code
        .render::<unicode::Dense1x2>()
        .quiet_zone(true)
        .module_dimensions(1, 1)
        .build())
}

fn required_string<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .ok_or_else(|| bifrost_core::BifrostError::Parse(format!("response missing '{field}'")))
}

fn parse_provider_update_args(args: &[String]) -> Result<Value> {
    let mut body = json!({});
    let mut agent_cfg = serde_json::Map::new();
    let mut enabled_flag: Option<bool> = None;
    let mut workspace_allowed_paths: Vec<String> = Vec::new();
    let mut clear_workspace_allowed_paths = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--display-name" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["display_name"] = json!(v);
                }
            }
            "--app-id" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["app_id"] = json!(v);
                }
            }
            "--secret" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let resolved = resolve_secret(v)
                        .map_err(|error| bifrost_core::BifrostError::Config(error.to_string()))?;
                    body["app_secret"] = json!(resolved);
                }
            }
            "--enable-long-connection" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["event_connection_enabled"] = json!(v.parse::<bool>().unwrap_or(false));
                }
            }
            "--enabled" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--enabled requires a value: true or false".to_string(),
                    ));
                };
                let flag = v.parse::<bool>().map_err(|_| {
                    bifrost_core::BifrostError::Config(format!(
                        "invalid --enabled '{v}': expected true or false"
                    ))
                })?;
                if enabled_flag.is_some_and(|prev| prev != flag) {
                    return Err(bifrost_core::BifrostError::Config(
                        "conflicting enable/disable flags provided".to_string(),
                    ));
                }
                enabled_flag = Some(flag);
                body["enabled"] = json!(flag);
            }
            "--enable" => {
                if enabled_flag == Some(false) {
                    return Err(bifrost_core::BifrostError::Config(
                        "--enable and --disable cannot be used together".to_string(),
                    ));
                }
                enabled_flag = Some(true);
                body["enabled"] = json!(true);
            }
            "--disable" => {
                if enabled_flag == Some(true) {
                    return Err(bifrost_core::BifrostError::Config(
                        "--enable and --disable cannot be used together".to_string(),
                    ));
                }
                enabled_flag = Some(false);
                body["enabled"] = json!(false);
            }
            "--owner-open-id" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["owner_open_id"] = json!(v);
                }
            }
            "--owner-auth-enabled" | "--owner-auth" => {
                let flag_name = args[i].as_str();
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(format!(
                        "{flag_name} requires a value: true or false"
                    )));
                };
                let flag = v.parse::<bool>().map_err(|_| {
                    bifrost_core::BifrostError::Config(format!(
                        "invalid {flag_name} '{v}': expected true or false"
                    ))
                })?;
                body["owner_auth_enabled"] = json!(flag);
            }
            "--non-owner-dm-policy" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--non-owner-dm-policy requires a value: deny, allow, or create_group"
                            .to_string(),
                    ));
                };
                body["non_owner_dm_policy"] = json!(parse_non_owner_dm_policy_arg(v)?);
            }
            "--mode" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--mode requires a value: manager or direct".to_string(),
                    ));
                };
                let normalized = v.trim().to_ascii_lowercase();
                if !matches!(normalized.as_str(), "manager" | "direct") {
                    return Err(bifrost_core::BifrostError::Config(format!(
                        "invalid --mode '{v}': must be 'manager' or 'direct'"
                    )));
                }
                agent_cfg.insert("mode".to_string(), json!(normalized));
            }
            "--security-mode" => {
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--security-mode requires a value: owner_manager, workspace_scoped, or strict_application"
                            .to_string(),
                    ));
                };
                let trimmed = v.trim();
                if trimmed.is_empty() {
                    agent_cfg.insert("security_mode".to_string(), Value::Null);
                } else {
                    agent_cfg.insert(
                        "security_mode".to_string(),
                        json!(parse_security_mode_arg(trimmed)?),
                    );
                }
            }
            "--workspace-allowed-path" => {
                if clear_workspace_allowed_paths {
                    return Err(bifrost_core::BifrostError::Config(
                        "--workspace-allowed-path and --clear-workspace-allowed-paths cannot be used together"
                            .to_string(),
                    ));
                }
                i += 1;
                let Some(v) = args.get(i) else {
                    return Err(bifrost_core::BifrostError::Config(
                        "--workspace-allowed-path requires an absolute directory path".to_string(),
                    ));
                };
                let clean = parse_workspace_allowed_path_arg(v)?;
                if !workspace_allowed_paths.contains(&clean) {
                    workspace_allowed_paths.push(clean);
                }
            }
            "--clear-workspace-allowed-paths" => {
                if !workspace_allowed_paths.is_empty() {
                    return Err(bifrost_core::BifrostError::Config(
                        "--workspace-allowed-path and --clear-workspace-allowed-paths cannot be used together"
                            .to_string(),
                    ));
                }
                clear_workspace_allowed_paths = true;
            }
            "--runner" | "--agent-runner" | "--agent-runner-id" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    if v.trim().is_empty() {
                        agent_cfg.insert("runner".to_string(), Value::Null);
                    } else {
                        agent_cfg.insert("runner".to_string(), json!(v));
                    }
                }
            }
            "--work-dir" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    if v.trim().is_empty() {
                        agent_cfg.insert("work_dir".to_string(), Value::Null);
                    } else {
                        agent_cfg.insert("work_dir".to_string(), json!(v));
                    }
                }
            }
            "--manager-session-scope" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let trimmed = v.trim();
                    if trimmed.is_empty() {
                        agent_cfg.insert("manager_session_scope".to_string(), Value::Null);
                    } else {
                        let normalized = match trimmed.to_ascii_lowercase().as_str() {
                            "unified" => "unified",
                            "per_conversation" | "per-conversation" => "per_conversation",
                            _ => {
                                return Err(bifrost_core::BifrostError::Config(format!(
                                    "invalid --manager-session-scope '{v}': must be 'unified' or 'per_conversation'"
                                )));
                            }
                        };
                        agent_cfg.insert("manager_session_scope".to_string(), json!(normalized));
                    }
                }
            }
            "--manager-workspace" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    if v.trim().is_empty() {
                        agent_cfg.insert("manager_workspace".to_string(), Value::Null);
                    } else {
                        agent_cfg.insert("manager_workspace".to_string(), json!(v));
                    }
                }
            }
            "--manager-max-concurrency" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let n = v.parse::<usize>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --manager-max-concurrency '{v}': expected positive integer"
                        ))
                    })?;
                    agent_cfg.insert("manager_max_concurrency".to_string(), json!(n));
                }
            }
            "--chat-max-concurrency" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let n = v.parse::<usize>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --chat-max-concurrency '{v}': expected positive integer"
                        ))
                    })?;
                    agent_cfg.insert("chat_max_concurrency".to_string(), json!(n));
                }
            }
            "--show-worker-progress-card" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let flag = v.parse::<bool>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --show-worker-progress-card '{v}': expected true or false"
                        ))
                    })?;
                    agent_cfg.insert("manager_show_worker_progress_card".to_string(), json!(flag));
                }
            }
            "--group-reply-in-thread" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    let flag = v.parse::<bool>().map_err(|_| {
                        bifrost_core::BifrostError::Config(format!(
                            "invalid --group-reply-in-thread '{v}': expected true or false"
                        ))
                    })?;
                    agent_cfg.insert("group_reply_in_thread".to_string(), json!(flag));
                }
            }
            "--base-url" => {
                return Err(bifrost_core::BifrostError::Config(
                    "base_url is managed by system and cannot be set via CLI".to_string(),
                ));
            }
            _ => {}
        }
        i += 1;
    }

    if clear_workspace_allowed_paths {
        agent_cfg.insert("workspace_allowed_paths".to_string(), Value::Null);
    } else if !workspace_allowed_paths.is_empty() {
        agent_cfg.insert(
            "workspace_allowed_paths".to_string(),
            json!(workspace_allowed_paths),
        );
    }

    if !agent_cfg.is_empty() {
        body["agent_config"] = Value::Object(agent_cfg);
    }

    Ok(body)
}

fn parse_non_owner_dm_policy_arg(raw: &str) -> Result<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "deny" | "allow" | "create_group" => Ok(normalized),
        _ => Err(bifrost_core::BifrostError::Config(format!(
            "invalid --non-owner-dm-policy '{raw}': must be 'deny', 'allow', or 'create_group'"
        ))),
    }
}

fn parse_security_mode_arg(raw: &str) -> Result<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "owner_manager" | "owner-manager" => Ok("owner_manager".to_string()),
        "workspace_scoped" | "workspace-scoped" => Ok("workspace_scoped".to_string()),
        "strict_application" | "strict-application" => Ok("strict_application".to_string()),
        _ => Err(bifrost_core::BifrostError::Config(format!(
            "invalid --security-mode '{raw}': must be 'owner_manager', 'workspace_scoped', or 'strict_application'"
        ))),
    }
}

fn parse_workspace_allowed_path_arg(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bifrost_core::BifrostError::Config(
            "--workspace-allowed-path cannot be empty".to_string(),
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(bifrost_core::BifrostError::Config(format!(
            "invalid --workspace-allowed-path '{trimmed}': must be an absolute path"
        )));
    }
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(bifrost_core::BifrostError::Config(format!(
            "invalid --workspace-allowed-path '{trimmed}': must not contain '..' path traversal"
        )));
    }
    let normalized = if trimmed.len() > 1 {
        let stripped = trimmed.trim_end_matches(['/', '\\']);
        if stripped.is_empty() {
            trimmed.to_string()
        } else {
            stripped.to_string()
        }
    } else {
        trimmed.to_string()
    };
    Ok(normalized)
}

fn print_provider_list(resp: &Value) {
    let empty = vec![];
    let providers = resp.as_array().unwrap_or(&empty);
    if providers.is_empty() {
        println!("{}", "No IM providers configured.".dimmed());
        return;
    }

    println!(
        "{:<20} {:<10} {:<10} {:<18} {:<14} {:<10} {:<12} {}",
        "ID".bold(),
        "TYPE".bold(),
        "MODE".bold(),
        "SECURITY".bold(),
        "DM_POLICY".bold(),
        "ENABLED".bold(),
        "CONNECTION".bold(),
        "APP_ID".bold()
    );
    println!("{}", "─".repeat(114));

    for p in providers {
        let id = p["id"].as_str().unwrap_or("-");
        let ptype = p["provider_type"].as_str().unwrap_or("-");
        let mode = p["agent_config"]["mode"].as_str().unwrap_or("manager");
        let security_mode = p["agent_config"]["security_mode"]
            .as_str()
            .unwrap_or("owner_manager");
        let dm_policy = if ptype == "feishu" {
            p["non_owner_dm_policy"].as_str().unwrap_or("deny")
        } else {
            "-"
        };
        let enabled = p["enabled"].as_bool().unwrap_or(false);
        let conn = if p["event_connection_enabled"].as_bool().unwrap_or(false) {
            "long-conn"
        } else {
            "webhook"
        };
        let app_id = p["app_id"].as_str().unwrap_or("-");
        let masked_app_id = if app_id.chars().count() > 8 {
            format!("{}***", truncate_chars_with_suffix(app_id, 8, ""))
        } else {
            app_id.to_string()
        };

        let enabled_str = if enabled {
            "yes".bright_green().to_string()
        } else {
            "no".bright_red().to_string()
        };

        println!(
            "{:<20} {:<10} {:<10} {:<18} {:<14} {:<10} {:<12} {}",
            id, ptype, mode, security_mode, dm_policy, enabled_str, conn, masked_app_id
        );
    }
}

fn print_provider_detail(p: &Value) {
    let id = p["id"].as_str().unwrap_or("-");
    let ptype = p["provider_type"].as_str().unwrap_or("-");
    let display_name = p["display_name"].as_str().unwrap_or("-");
    let mode = p["agent_config"]["mode"].as_str().unwrap_or("manager");
    let security_mode = p["agent_config"]["security_mode"]
        .as_str()
        .unwrap_or("owner_manager");
    let session_scope = p["agent_config"]["manager_session_scope"]
        .as_str()
        .unwrap_or("per_conversation");
    let enabled = p["enabled"].as_bool().unwrap_or(false);
    let conn = if p["event_connection_enabled"].as_bool().unwrap_or(false) {
        "long-conn"
    } else {
        "webhook"
    };
    let owner = p["owner_open_id"].as_str().unwrap_or("-");
    let owner_auth = p["owner_auth_enabled"].as_bool().unwrap_or(true);
    let dm_policy = p["non_owner_dm_policy"].as_str().unwrap_or("deny");
    let app_id = p["app_id"].as_str().unwrap_or("-");
    let secret_configured = p["secret_configured"].as_bool().unwrap_or(false);

    println!(
        "{} Provider: {}",
        "●".bright_cyan(),
        id.bright_white().bold()
    );
    println!("  Display Name:        {}", display_name);
    println!("  Type:                {}", ptype);
    println!("  Mode:                {}", mode);
    println!("  Security Mode:       {}", security_mode);
    if let Some(paths) = p["agent_config"]["workspace_allowed_paths"].as_array() {
        let rendered: Vec<&str> = paths.iter().filter_map(Value::as_str).collect();
        if !rendered.is_empty() {
            println!("  Allowed Paths:       {}", rendered.join(", "));
        }
    }
    println!(
        "  Enabled:             {}",
        if enabled { "yes" } else { "no" }
    );
    println!("  Connection:          {}", conn);
    println!("  App ID:              {}", app_id);
    println!(
        "  Secret Configured:   {}",
        if secret_configured { "yes" } else { "no" }
    );
    println!("  Owner Open ID:       {}", owner);
    if ptype == "feishu" {
        println!("  Owner Auth Enabled:  {}", owner_auth);
        println!("  Non-Owner DM Policy: {}", dm_policy);
        let group_thread = p["agent_config"]["group_reply_in_thread"]
            .as_bool()
            .unwrap_or(true);
        println!("  Group Auto-Thread:   {}", group_thread);
    }
    println!("  Session Scope:       {}", session_scope);
    if let Some(ws) = p["agent_config"]["manager_workspace"].as_str() {
        println!("  Manager Workspace:   {}", ws);
    }
    if let Some(n) = p["agent_config"]["manager_max_concurrency"].as_u64() {
        println!("  Max Workers:         {}", n);
    }
    if let Some(n) = p["agent_config"]["chat_max_concurrency"].as_u64() {
        println!("  Max Chat Sessions:   {}", n);
    }
    if let Some(runner) = p["agent_config"]["runner"].as_str() {
        println!("  Runner:              {}", runner);
    }
    if let Some(work_dir) = p["agent_config"]["work_dir"].as_str() {
        println!("  Work Dir:            {}", work_dir);
    }
}

fn print_provider_status(name: &str, resp: &Value) {
    println!(
        "{} Provider: {}",
        "●".bright_cyan(),
        name.bright_white().bold()
    );
    let state = resp["state"].as_str().unwrap_or("unknown");
    let state_colored = match state {
        "connected" => state.bright_green().to_string(),
        "connecting" | "reconnecting" => state.bright_yellow().to_string(),
        "disconnected" | "failed" => state.bright_red().to_string(),
        _ => state.dimmed().to_string(),
    };
    println!("  State:           {}", state_colored);

    if let Some(ts) = resp["last_connected_at"].as_i64() {
        println!("  Last Connected:  {}", format_timestamp(ts));
    }
    if let Some(ts) = resp["last_event_at"].as_i64() {
        println!("  Last Event:      {}", format_timestamp(ts));
    }
    if let Some(count) = resp["reconnect_count"].as_u64() {
        println!("  Reconnects:      {}", count);
    }
    if let Some(err) = resp["last_error"].as_str() {
        println!("  Last Error:      {}", err.bright_red());
    }
}

fn print_provider_capabilities(resp: &Value, format: &str) -> Result<()> {
    if format == "json" {
        let rendered = serde_json::to_string(resp).map_err(im_json_error)?;
        println!("{rendered}");
        return Ok(());
    }
    if format == "json-pretty" {
        let rendered = serde_json::to_string_pretty(resp).map_err(im_json_error)?;
        println!("{rendered}");
        return Ok(());
    }
    let provider_id = resp["provider_id"].as_str().unwrap_or("unknown");
    let provider_type = resp["provider_type"].as_str().unwrap_or("unknown");
    println!("Provider '{provider_id}' ({provider_type})");
    println!("  Destinations: {}", string_array(&resp["destinations"]));
    println!(
        "  Receive ID types: {}",
        string_array(&resp["receive_id_types"])
    );
    let requires_context = resp["requires_context"].as_bool().unwrap_or(false);
    println!("  Requires inbound context: {requires_context}");
    let estimate = &resp["delivery"];
    if estimate["local_estimate"] == true {
        if let Some(error) = estimate["error"].as_str() {
            println!("  Local delivery estimate unavailable: {error}");
        } else {
            println!("  Owner window (local estimate): {} attempts / {} configured, {} pending, {} tool finishes reserved",
                estimate["attempts"], estimate["policy"]["limit"], estimate["pending"], estimate["reserved_tool_finishes"]);
            if let Some(reason) = estimate["proactive_block"].as_str() {
                println!("  Proactive delivery unavailable: {reason}");
            }
        }
    }
    if let Some(parts) = resp["parts"].as_object() {
        println!("  Content parts:");
        for (kind, capability) in parts {
            let mut detail = capability["support"]
                .as_str()
                .unwrap_or("unknown")
                .to_string();
            if let Some(delivered_as) = capability["delivered_as"].as_str() {
                detail.push_str(&format!(" → {delivered_as}"));
            }
            if let Some(max_bytes) = capability["max_bytes"].as_u64() {
                detail.push_str(&format!(" (max {max_bytes} bytes)"));
            }
            println!("    {kind}: {detail}");
            if let Some(reason) = capability["reason"].as_str() {
                println!("      {reason}");
            }
        }
    }
    Ok(())
}
#[rustfmt::skip] fn string_array(value: &Value) -> String { value.as_array().map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default() }
// ─── Target ──────────────────────────────────────────────────────────────────

fn handle_im_target(host: &str, port: u16, args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str());
    match sub {
        Some("list") => {
            let url = api_url(host, port, "/targets");
            let resp = http_get(&url)?;
            print_target_list(&resp);
            Ok(())
        }
        Some("add") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("target name required".to_string())
            })?;
            let mut body = parse_target_add_args(name, &args[2..])?;
            ensure_provider_in_body(host, port, &mut body)?;
            let url = api_url(host, port, "/targets");
            let resp = http_post(&url, &body)?;
            println!(
                "{} Target '{}' created.",
                "✓".bright_green(),
                resp["id"].as_str().unwrap_or(name)
            );
            Ok(())
        }
        Some("update") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("target name required".to_string())
            })?;
            let body = parse_target_update_args(&args[2..])?;
            let url = api_url(host, port, &format!("/targets/{}", name));
            let resp = http_patch(&url, &body)?;
            println!(
                "{} Target '{}' updated.",
                "✓".bright_green(),
                resp["id"].as_str().unwrap_or(name)
            );
            Ok(())
        }
        Some("delete") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("target name required".to_string())
            })?;
            let url = api_url(host, port, &format!("/targets/{}", name));
            http_delete(&url)?;
            println!("{} Target '{}' deleted.", "✓".bright_green(), name);
            Ok(())
        }
        _ => {
            eprintln!("Usage: bifrost im target <list|add|update|delete>");
            Ok(())
        }
    }
}

fn parse_target_add_args(name: &str, args: &[String]) -> Result<Value> {
    let mut body = json!({
        "id": name,
        "display_name": name,
        "default_msg_type": "text",
        "enabled": true,
    });

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                i += 1;
                body["provider_id"] = json!(required_send_arg(args, i, "--provider")?);
            }
            "--receive-id-type" => {
                i += 1;
                body["receive_id_type"] = json!(required_send_arg(args, i, "--receive-id-type")?);
            }
            "--receive-id" => {
                i += 1;
                body["receive_id"] = json!(required_send_arg(args, i, "--receive-id")?);
            }
            "--display-name" => {
                i += 1;
                body["display_name"] = json!(required_send_arg(args, i, "--display-name")?);
            }
            "--msg-type" => {
                i += 1;
                body["default_msg_type"] = json!(required_send_arg(args, i, "--msg-type")?);
            }
            value => {
                return Err(bifrost_core::BifrostError::Config(format!(
                    "unknown im target add option '{value}'"
                )))
            }
        }
        i += 1;
    }

    if body["receive_id_type"].as_str().is_none() || body["receive_id"].as_str().is_none() {
        return Err(bifrost_core::BifrostError::Config(
            "--receive-id-type and --receive-id are required".to_string(),
        ));
    }

    Ok(body)
}

fn parse_target_update_args(args: &[String]) -> Result<Value> {
    let mut body = json!({});

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--receive-id" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["receive_id"] = json!(v);
                }
            }
            "--display-name" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["display_name"] = json!(v);
                }
            }
            "--enabled" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["enabled"] = json!(v.parse::<bool>().unwrap_or(true));
                }
            }
            _ => {}
        }
        i += 1;
    }

    Ok(body)
}

fn print_target_list(resp: &Value) {
    let empty = vec![];
    let targets = resp.as_array().unwrap_or(&empty);
    if targets.is_empty() {
        println!("{}", "No IM targets configured.".dimmed());
        return;
    }

    println!(
        "{:<20} {:<15} {:<12} {:<10} {}",
        "ID".bold(),
        "PROVIDER".bold(),
        "ID_TYPE".bold(),
        "ENABLED".bold(),
        "RECEIVE_ID".bold()
    );
    println!("{}", "─".repeat(75));

    for t in targets {
        let id = t["id"].as_str().unwrap_or("-");
        let provider = t["provider_id"].as_str().unwrap_or("-");
        let id_type = t["receive_id_type"].as_str().unwrap_or("-");
        let enabled = t["enabled"].as_bool().unwrap_or(false);
        let receive_id = t["receive_id"].as_str().unwrap_or("-");
        let masked_id = if receive_id.chars().count() > 10 {
            format!("{}***", truncate_chars_with_suffix(receive_id, 10, ""))
        } else {
            receive_id.to_string()
        };

        let enabled_str = if enabled {
            "yes".bright_green().to_string()
        } else {
            "no".bright_red().to_string()
        };

        println!(
            "{:<20} {:<15} {:<12} {:<10} {}",
            id, provider, id_type, enabled_str, masked_id
        );
    }
}

// ─── Send ────────────────────────────────────────────────────────────────────

fn handle_im_send(host: &str, port: u16, args: &[String]) -> Result<()> {
    let send_args = parse_send_args(args)?;
    if send_args.help {
        print_im_send_help();
        return Ok(());
    }
    let provider_id = resolve_send_provider_id(host, port, &send_args)?;

    let capabilities_url = provider_url(host, port, &provider_id, "/capabilities");
    let capabilities = http_get(&capabilities_url)?;
    let parts = prepare_send_parts(host, port, &provider_id, &send_args, &capabilities)?;
    let body = build_send_body(&provider_id, &send_args, parts)?;

    let url = api_url(host, port, "/messages/send");
    let (_http_status, resp) = http_post_with_status(&url, &body)?;
    print_send_response(&resp, &send_args.output_format)?;
    (resp["status"].as_str() == Some("success"))
        .then_some(())
        .ok_or_else(|| {
            bifrost_core::BifrostError::Config(format!(
                "IM send completed with status '{}'",
                resp["status"].as_str().unwrap_or("failed")
            ))
        })
}
enum ImSendPartArg {
    TextFile(String),
    Quote(String),
    Audio(String),
    Video(String),
    Progress(String),
    Text(String),
    Post(String),
    PostFile(String),
    Markdown(String),
    MarkdownFile(String),
    ImageFile(String),
    ImageKey(String),
    File(String),
    FileKey(String),
    CardFile(String),
    CardJson(String),
}
#[derive(Default)]
struct ImSendArgs {
    require_native: bool,
    task_id: Option<String>,
    run_id: Option<String>,
    tool_id: Option<String>,
    tool_name: Option<String>,
    provider: Option<String>,
    bot_id: Option<String>,
    bot_name: Option<String>,
    target: Option<String>,
    chat_id: Option<String>,
    receive_id_type: Option<String>,
    receive_id: Option<String>,
    reply_to: Option<String>,
    reply_in_thread: bool,
    owner: bool,
    parts: Vec<ImSendPartArg>,
    follow_ups: Vec<String>,
    card_title: Option<String>,
    card_text: Option<String>,
    card_image_file: Option<String>,
    card_image_key: Option<String>,
    card_image_alt: Option<String>,
    image_type: Option<String>,
    idempotency_key: Option<String>,
    output_format: String,
    help: bool,
}
impl std::fmt::Debug for ImSendArgs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ImSendArgs")
            .field("provider", &self.provider)
            .field("bot_id", &self.bot_id)
            .field("bot_name", &self.bot_name)
            .field(
                "destination",
                &self.target.as_ref().or(self.chat_id.as_ref()),
            )
            .field("part_count", &self.parts.len())
            .field("output_format", &self.output_format)
            .finish_non_exhaustive()
    }
}

fn parse_send_args(args: &[String]) -> Result<ImSendArgs> {
    let mut parsed = ImSendArgs {
        output_format: "human".to_string(),
        ..ImSendArgs::default()
    };
    let mut positional_provider = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => parsed.help = true,
            "--provider" => parsed.provider = Some(next_send_arg(args, &mut i)?),
            "--bot-id" => parsed.bot_id = Some(next_send_arg(args, &mut i)?),
            "--bot-name" => parsed.bot_name = Some(next_send_arg(args, &mut i)?),
            "--target" => parsed.target = Some(next_send_arg(args, &mut i)?),
            "--owner" => parsed.owner = true,
            "--chat-id" => parsed.chat_id = Some(next_send_arg(args, &mut i)?),
            "--receive-id-type" => parsed.receive_id_type = Some(next_send_arg(args, &mut i)?),
            "--receive-id" => parsed.receive_id = Some(next_send_arg(args, &mut i)?),
            "--reply-to" | "--reply-to-message-id" => {
                parsed.reply_to = Some(next_send_arg(args, &mut i)?)
            }
            "--reply-in-thread" => parsed.reply_in_thread = true,
            "--require-native" => parsed.require_native = true,
            "--text-file" => parsed
                .parts
                .push(ImSendPartArg::TextFile(next_send_arg(args, &mut i)?)),
            "--quote" => parsed
                .parts
                .push(ImSendPartArg::Quote(next_send_arg(args, &mut i)?)),
            "--video" => parsed
                .parts
                .push(ImSendPartArg::Video(next_send_arg(args, &mut i)?)),
            "--audio" => parsed
                .parts
                .push(ImSendPartArg::Audio(next_send_arg(args, &mut i)?)),
            "--progress" => parsed
                .parts
                .push(ImSendPartArg::Progress(next_send_arg(args, &mut i)?)),
            "--run-id" => parsed.run_id = Some(next_send_arg(args, &mut i)?),
            "--task-id" => parsed.task_id = Some(next_send_arg(args, &mut i)?),
            "--tool-id" => parsed.tool_id = Some(next_send_arg(args, &mut i)?),
            "--tool-name" => parsed.tool_name = Some(next_send_arg(args, &mut i)?),
            "--text" => parsed
                .parts
                .push(ImSendPartArg::Text(next_send_arg(args, &mut i)?)),
            "--post" => parsed
                .parts
                .push(ImSendPartArg::Post(next_send_arg(args, &mut i)?)),
            "--post-file" => parsed
                .parts
                .push(ImSendPartArg::PostFile(next_send_arg(args, &mut i)?)),
            "--markdown" => parsed
                .parts
                .push(ImSendPartArg::Markdown(next_send_arg(args, &mut i)?)),
            "--markdown-file" => parsed
                .parts
                .push(ImSendPartArg::MarkdownFile(next_send_arg(args, &mut i)?)),
            "--image" | "--image-file" => parsed
                .parts
                .push(ImSendPartArg::ImageFile(next_send_arg(args, &mut i)?)),
            "--image-key" => parsed
                .parts
                .push(ImSendPartArg::ImageKey(next_send_arg(args, &mut i)?)),
            "--file" => parsed
                .parts
                .push(ImSendPartArg::File(next_send_arg(args, &mut i)?)),
            "--file-key" => parsed
                .parts
                .push(ImSendPartArg::FileKey(next_send_arg(args, &mut i)?)),
            "--card-file" => parsed
                .parts
                .push(ImSendPartArg::CardFile(next_send_arg(args, &mut i)?)),
            "--card-json" => parsed
                .parts
                .push(ImSendPartArg::CardJson(next_send_arg(args, &mut i)?)),
            "--card-title" => parsed.card_title = Some(next_send_arg(args, &mut i)?),
            "--card-text" => parsed.card_text = Some(next_send_arg(args, &mut i)?),
            "--card-image-file" => parsed.card_image_file = Some(next_send_arg(args, &mut i)?),
            "--card-image-key" => parsed.card_image_key = Some(next_send_arg(args, &mut i)?),
            "--card-image-alt" => parsed.card_image_alt = Some(next_send_arg(args, &mut i)?),
            "--image-type" => parsed.image_type = Some(next_send_arg(args, &mut i)?),
            "--follow-up" => {
                let item = next_send_arg(args, &mut i)?;
                let cleaned = item.split_whitespace().collect::<Vec<_>>().join(" ");
                if !cleaned.is_empty()
                    && parsed.follow_ups.len() < 3
                    && !parsed
                        .follow_ups
                        .iter()
                        .any(|existing| existing == &cleaned)
                {
                    parsed.follow_ups.push(cleaned);
                }
            }
            "--idempotency-key" => parsed.idempotency_key = Some(next_send_arg(args, &mut i)?),
            "--format" => parsed.output_format = next_send_arg(args, &mut i)?,
            value if value.starts_with('-') => {
                return send_config_error(format!("unknown im send option '{value}'"))
            }
            value => {
                if positional_provider.replace(value.to_string()).is_some() {
                    return send_config_error("only one provider positional argument is allowed");
                }
            }
        }
        i += 1;
    }

    if parsed.help {
        return Ok(parsed);
    }
    if parsed.provider.is_some() && positional_provider.is_some() {
        return send_config_error(
            "provider positional argument and --provider are mutually exclusive",
        );
    }
    parsed.provider = parsed.provider.or(positional_provider);
    if parsed.provider.is_some() && (parsed.bot_id.is_some() || parsed.bot_name.is_some()) {
        return send_config_error(
            "PROVIDER/--provider and --bot-id/--bot-name are mutually exclusive",
        );
    }
    let destination_count = usize::from(parsed.owner)
        + usize::from(parsed.target.is_some())
        + usize::from(parsed.chat_id.is_some())
        + usize::from(parsed.receive_id.is_some() || parsed.receive_id_type.is_some());
    if destination_count > 1 {
        return send_config_error(
            "--owner, --target, --chat-id, and --receive-id are mutually exclusive",
        );
    }
    if parsed.receive_id.is_some() != parsed.receive_id_type.is_some() {
        return send_config_error("--receive-id and --receive-id-type must be provided together");
    }
    if !matches!(
        parsed.output_format.as_str(),
        "human" | "json" | "json-pretty"
    ) {
        return send_config_error("--format must be one of: human, json, json-pretty");
    }
    let mut progress = false;
    for part in &parsed.parts {
        if let ImSendPartArg::Progress(state) = part {
            progress = true;
            let tool = matches!(state.as_str(), "start" | "success" | "failed" | "cancelled");
            if (!tool && !matches!(state.as_str(), "running" | "waiting" | "checking"))
                || parsed.run_id.is_none()
                || parsed.task_id.is_none()
                || parsed.tool_id.is_some() != tool
                || parsed.tool_name.is_some() != tool
            {
                return send_config_error("--progress needs --task-id and --run-id. Tool events also need --tool-id and --tool-name");
            }
        }
    }
    if !progress
        && (parsed.task_id.is_some()
            || parsed.run_id.is_some()
            || parsed.tool_id.is_some()
            || parsed.tool_name.is_some())
    {
        return send_config_error("task, run and tool identifiers require --progress");
    }
    let has_rich_card = parsed.card_title.is_some()
        || parsed.card_text.is_some()
        || parsed.card_image_file.is_some()
        || parsed.card_image_key.is_some()
        || parsed.card_image_alt.is_some();
    if parsed.parts.is_empty() && !has_rich_card {
        return send_config_error("at least one of --text, --text-file, --post, --post-file, --markdown, --markdown-file, --image, --file, --video, --audio, --quote, --progress, --card-file, or --card-json is required");
    }
    Ok(parsed)
}
fn resolve_send_provider_id(host: &str, port: u16, args: &ImSendArgs) -> Result<String> {
    if let Some(provider_id) = &args.provider {
        return Ok(provider_id.clone());
    }
    if args.bot_id.is_some() || args.bot_name.is_some() {
        let mut body = json!({});
        if let Some(bot_id) = &args.bot_id {
            body["bot_id"] = json!(bot_id);
        }
        if let Some(bot_name) = &args.bot_name {
            body["bot_name"] = json!(bot_name);
        }
        let response = http_post(&api_url(host, port, "/providers/resolve"), &body)?;
        return resolved_provider_id(&response);
    }
    select_provider_interactively(host, port)
}
#[rustfmt::skip] fn required_send_arg<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str> { args.get(index).map(String::as_str).filter(|value| !value.is_empty()).ok_or_else(|| bifrost_core::BifrostError::Config(format!("{flag} requires a non-empty value"))) }
fn next_send_arg(args: &[String], index: &mut usize) -> Result<String> {
    let flag = args[*index].as_str();
    *index += 1;
    required_send_arg(args, *index, flag).map(str::to_string)
}
#[rustfmt::skip] fn send_config_error<T>(message: impl Into<String>) -> Result<T> { Err(bifrost_core::BifrostError::Config(message.into())) }
#[rustfmt::skip] fn resolved_provider_id(response: &Value) -> Result<String> { response["provider_id"].as_str().filter(|value| !value.trim().is_empty()).map(str::to_string).ok_or_else(|| bifrost_core::BifrostError::Parse("provider resolve response is missing provider_id".to_string())) }
/// Strips disallowed C0 control characters (including `\x07` BEL, `\x08` BS, `\x00` NUL, etc.)
/// and ASCII DEL (`\x7F`) from outbound IM text while strictly preserving `\n`, `\r`, `\t`,
/// printable ASCII, Markdown syntax, and all UTF-8 characters (Chinese, Emoji, ZWJ sequences).
fn sanitize_im_text(input: &str) -> String {
    input
        .chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{0000}'..='\u{0008}'
                    | '\u{000B}'..='\u{000C}'
                    | '\u{000E}'..='\u{001F}'
                    | '\u{007F}'
            )
        })
        .collect()
}

fn build_send_body(provider_id: &str, args: &ImSendArgs, parts: Vec<Value>) -> Result<Value> {
    let destination = if let Some(target_id) = &args.target {
        json!({ "mode": "target", "target_id": target_id })
    } else if let Some(chat_id) = &args.chat_id {
        json!({ "mode": "direct", "receive_id_type": "chat_id", "receive_id": chat_id })
    } else if let (Some(receive_id_type), Some(receive_id)) =
        (&args.receive_id_type, &args.receive_id)
    {
        json!({ "mode": "direct", "receive_id_type": receive_id_type, "receive_id": receive_id })
    } else {
        json!({ "mode": "owner" })
    };
    let mut body =
        json!({ "provider_id": provider_id, "destination": destination, "parts": parts });
    if args.require_native {
        body["require_native"] = json!(true);
    }
    if let Some(reply_to) = &args.reply_to {
        body["reply_to_message_id"] = json!(reply_to);
    }
    if args.reply_in_thread {
        body["reply_in_thread"] = json!(true);
    }
    if let Some(key) = &args.idempotency_key {
        body["idempotency_key"] = json!(key);
    }
    if !args.follow_ups.is_empty() {
        let cleaned_follow_ups: Vec<String> = args
            .follow_ups
            .iter()
            .map(|item| sanitize_im_text(item))
            .collect();
        body["follow_ups"] = json!(cleaned_follow_ups);
    }
    Ok(body)
}
fn prepare_send_parts(
    host: &str,
    port: u16,
    provider_id: &str,
    args: &ImSendArgs,
    capabilities: &Value,
) -> Result<Vec<Value>> {
    let mut parts = Vec::new();
    let card_kind =
        if !args.require_native && capabilities["parts"]["card"]["support"] == "degraded" {
            "card"
        } else {
            "native_card"
        };
    for part in &args.parts {
        let kind = match part {
            ImSendPartArg::TextFile(_) => "text",
            ImSendPartArg::Quote(_) => "quote",
            ImSendPartArg::Audio(_) => "audio",
            ImSendPartArg::Video(_) => "video",
            ImSendPartArg::Progress(_) => {
                if args.tool_id.is_some() {
                    "tool_progress"
                } else {
                    "status"
                }
            }
            ImSendPartArg::Text(_) => "text",
            ImSendPartArg::Post(_) | ImSendPartArg::PostFile(_) => "post",
            ImSendPartArg::Markdown(_) | ImSendPartArg::MarkdownFile(_) => "markdown",
            ImSendPartArg::ImageFile(_) | ImSendPartArg::ImageKey(_) => "image",
            ImSendPartArg::File(_) | ImSendPartArg::FileKey(_) => "file",
            ImSendPartArg::CardFile(_) | ImSendPartArg::CardJson(_)
                if capabilities["parts"]["card"]["support"] == "degraded" =>
            {
                "card"
            }
            ImSendPartArg::CardFile(_) | ImSendPartArg::CardJson(_) => card_kind,
        };
        ensure_send_capability(capabilities, kind)?;
        let mut value = match part {
            ImSendPartArg::TextFile(path) => scalar_send_part(
                "text",
                "text",
                sanitize_im_text(&read_text_send_file(path, "plain text")?),
            ),
            ImSendPartArg::Quote(text) => scalar_send_part("quote", "text", sanitize_im_text(text)),
            ImSendPartArg::Audio(path) | ImSendPartArg::Video(path) => {
                let key =
                    upload_send_key(host, port, provider_id, "file", path, args, capabilities)?;
                scalar_send_part(kind, "file_key", key)
            }
            ImSendPartArg::Progress(state) => {
                if args.run_id.is_none()
                    || args.task_id.is_none()
                    || args.tool_id.is_some() != args.tool_name.is_some()
                {
                    return send_config_error("--progress requires --run-id and --task-id; pair --tool-id with --tool-name");
                }
                json!({"type":"progress","task_id":args.task_id,"run_id":args.run_id,"tool_id":args.tool_id,"tool_name":args.tool_name,"state":state})
            }
            ImSendPartArg::Text(text) => scalar_send_part("text", "text", sanitize_im_text(text)),
            ImSendPartArg::Post(text) => scalar_send_part("post", "text", sanitize_im_text(text)),
            ImSendPartArg::PostFile(path) => scalar_send_part(
                "post",
                "text",
                sanitize_im_text(&read_text_send_file(path, "post Markdown")?),
            ),
            ImSendPartArg::Markdown(text) => {
                scalar_send_part("markdown", "text", sanitize_im_text(text))
            }
            ImSendPartArg::MarkdownFile(path) => scalar_send_part(
                "markdown",
                "text",
                sanitize_im_text(&read_text_send_file(path, "Markdown")?),
            ),
            ImSendPartArg::ImageFile(path) => scalar_send_part(
                "image",
                "image_key",
                upload_send_key(host, port, provider_id, "image", path, args, capabilities)?,
            ),
            ImSendPartArg::ImageKey(key) => scalar_send_part("image", "image_key", key.as_str()),
            ImSendPartArg::File(path) => {
                let key =
                    upload_send_key(host, port, provider_id, "file", path, args, capabilities)?;
                file_send_part(key, send_file_name(path))
            }
            ImSendPartArg::FileKey(key) => scalar_send_part("file", "file_key", key.as_str()),
            ImSendPartArg::CardFile(path) => {
                native_card_send_part(parse_card_json(&read_text_send_file(path, "card JSON")?)?)
            }
            ImSendPartArg::CardJson(card) => native_card_send_part(parse_card_json(card)?),
        };
        if kind == "card" {
            value["type"] = json!("card");
        }
        parts.push(value);
    }
    if args.card_title.is_some()
        || args.card_text.is_some()
        || args.card_image_file.is_some()
        || args.card_image_key.is_some()
        || args.card_image_alt.is_some()
    {
        ensure_send_capability(capabilities, card_kind)?;
        let image_key = if let Some(path) = &args.card_image_file {
            ensure_send_capability(capabilities, "image")?;
            Some(upload_send_key(
                host,
                port,
                provider_id,
                "image",
                path,
                args,
                capabilities,
            )?)
        } else {
            args.card_image_key.as_ref().map(|key| json!(key))
        };
        let mut elements = Vec::new();
        if let Some(image_key) = image_key {
            let clean_alt = args
                .card_image_alt
                .as_deref()
                .map(sanitize_im_text)
                .unwrap_or_else(|| "image".to_string());
            if card_kind == "card" {
                parts.push(scalar_send_part("image", "image_key", image_key));
            } else {
                elements.push(card_image_element(image_key, &clean_alt));
            }
        }
        if let Some(text) = &args.card_text {
            elements.push(json!({ "tag": "markdown", "content": sanitize_im_text(text) }));
        }
        let mut card = json!({ "config": { "wide_screen_mode": true }, "elements": elements });
        if let Some(title) = &args.card_title {
            card["header"] = card_header(&sanitize_im_text(title));
        }
        if card_kind == "native_card" || args.card_title.is_some() || args.card_text.is_some() {
            parts.push(json!({ "type": card_kind, "card": card }));
        }
    }

    Ok(parts)
}
fn scalar_send_part(kind: &str, field: &str, value: impl Into<Value>) -> Value {
    let mut part = json!({ "type": kind });
    part[field] = value.into();
    part
}
fn file_send_part(key: Value, file_name: &str) -> Value {
    json!({ "type": "file", "file_key": key, "file_name": file_name })
}

fn native_card_send_part(card: Value) -> Value {
    json!({ "type": "native_card", "card": card })
}
fn card_image_element(image_key: Value, alt: &str) -> Value {
    json!({ "tag": "img", "img_key": image_key, "alt": { "tag": "plain_text", "content": alt } })
}

fn card_header(title: &str) -> Value {
    json!({ "template": "blue", "title": { "tag": "plain_text", "content": title } })
}
fn send_file_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("attachment")
}
fn upload_send_key(
    host: &str,
    port: u16,
    provider_id: &str,
    kind: &str,
    path: &str,
    args: &ImSendArgs,
    capabilities: &Value,
) -> Result<Value> {
    let (image_type, fallback) = if kind == "image" {
        (args.image_type.as_deref(), 10 * 1024 * 1024)
    } else {
        (None, 30 * 1024 * 1024)
    };
    Ok(upload_send_file(
        host,
        port,
        provider_id,
        kind,
        path,
        image_type,
        send_capability_max_bytes(capabilities, kind, fallback),
    )?["key"]
        .clone())
}
fn ensure_send_capability(capabilities: &Value, kind: &str) -> Result<()> {
    let capability = capabilities
        .get("parts")
        .and_then(|parts| parts.get(kind))
        .ok_or_else(|| {
            bifrost_core::BifrostError::Config(format!(
                "provider does not declare the '{kind}' send capability"
            ))
        })?;
    if capability["support"].as_str() == Some("unsupported") {
        return Err(bifrost_core::BifrostError::Config(
            capability["reason"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| format!("provider does not support {kind}")),
        ));
    }
    Ok(())
}

fn send_capability_max_bytes(capabilities: &Value, kind: &str, fallback: u64) -> u64 {
    capabilities["parts"][kind]["max_bytes"]
        .as_u64()
        .unwrap_or(fallback)
}

fn read_text_send_file(path: &str, label: &str) -> Result<String> {
    fs::read_to_string(Path::new(path)).map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!("failed to read {label} file '{path}': {error}"),
        ))
    })
}
fn parse_card_json(content: &str) -> Result<Value> {
    let card: Value = serde_json::from_str(content).map_err(|error| {
        bifrost_core::BifrostError::Parse(format!("invalid card JSON: {error}"))
    })?;
    if !card.is_object() {
        return Err(bifrost_core::BifrostError::Config(
            "card JSON must be an object".to_string(),
        ));
    }
    Ok(card)
}
fn upload_send_file(
    host: &str,
    port: u16,
    provider_id: &str,
    kind: &str,
    path: &str,
    image_type: Option<&str>,
    max_bytes: u64,
) -> Result<Value> {
    let path_ref = Path::new(path);
    let metadata = fs::metadata(path_ref).map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!("failed to inspect {kind} file '{path}': {error}"),
        ))
    })?;
    if !metadata.is_file() {
        return send_config_error(format!("{kind} path '{path}' is not a regular file"));
    }
    if metadata.len() == 0 || metadata.len() > max_bytes {
        return send_config_error(format!(
            "{kind} file must be between 1 and {max_bytes} bytes"
        ));
    }
    let bytes = fs::read(path_ref).map_err(|error| {
        bifrost_core::BifrostError::Io(std::io::Error::new(
            error.kind(),
            format!("failed to read {kind} file '{path}': {error}"),
        ))
    })?;
    let file_name = path_ref
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            bifrost_core::BifrostError::Config("file name must be valid UTF-8".to_string())
        })?;
    let mime_type = upload_mime_type(kind, file_name);
    let mut url = upload_send_url(host, port, provider_id, kind, file_name, mime_type);
    if let Some(image_type) = image_type {
        url.push_str("&image_type=");
        url.push_str(&urlencoding::encode(image_type));
    }
    http_post_bytes(&url, &bytes, mime_type)
}
fn upload_mime_type(kind: &str, file_name: &str) -> &'static str {
    if kind == "image" {
        guess_image_mime_type(file_name).unwrap_or("application/octet-stream")
    } else {
        guess_video_mime_type(file_name).unwrap_or("application/octet-stream")
    }
}
#[rustfmt::skip] fn upload_send_url(host: &str, port: u16, provider_id: &str, kind: &str, file_name: &str, mime_type: &str) -> String { format!("{}?provider_id={}&kind={}&file_name={}&mime_type={}", api_url(host, port, "/messages/upload"), urlencoding::encode(provider_id), urlencoding::encode(kind), urlencoding::encode(file_name), urlencoding::encode(mime_type)) }
fn print_send_response(response: &Value, format: &str) -> Result<()> {
    let rendered = match format {
        "json" => serde_json::to_string(response).map_err(im_json_error)?,
        "json-pretty" => serde_json::to_string_pretty(response).map_err(im_json_error)?,
        _ => format_send_response_human(response),
    };
    println!("{rendered}");
    Ok(())
}
#[rustfmt::skip]
fn format_send_response_human(response: &Value) -> String {
    let status = response["status"].as_str().unwrap_or("failed");
    let glyph = if status == "success" { "✓" } else { "!" };
    let bundle = response["bundle_id"].as_str().unwrap_or("unknown");
    let provider = response["provider_id"].as_str().unwrap_or("unknown");
    let destination = response["destination"].as_str().unwrap_or("unknown");
    let mut lines = vec![format!("{glyph} IM bundle {bundle} via '{provider}' to {destination}: {status}")];
    for receipt in response["receipts"].as_array().into_iter().flatten() {
        let index = receipt["index"].as_u64().unwrap_or(0) + 1;
        let receipt_status = receipt["status"].as_str().unwrap_or("failed");
        let glyph = match receipt_status {"success"=>"✓","deferred"=>"… deferred",_=>"✗"};
        let requested = receipt["requested_kind"].as_str().unwrap_or("unknown");
        let delivered = receipt["delivered_kind"].as_str().unwrap_or("unknown");
        let suffix = receipt["message_id"].as_str().map(|value| format!(" ({value})")).unwrap_or_default();
        lines.push(format!("  {glyph} part {index} {requested} → {delivered}{suffix}"));
        if let Some(warning) = receipt["warning"].as_str() {
            lines.push(format!("    warning: {warning}"));
        }
        if let Some(error) = receipt["error"].as_str() {
            lines.push(format!("    error: {error}"));
        }
    }
    lines.join("\n")
}
#[rustfmt::skip] fn im_json_error(error: serde_json::Error) -> bifrost_core::BifrostError { bifrost_core::BifrostError::Parse(format!("failed to format response: {error}")) }
fn print_im_send_help() {
    println!("bifrost im send - send ordered content parts through an IM provider");
    println!();
    println!("USAGE:");
    println!("    bifrost im send [PROVIDER] [DESTINATION] <CONTENT>...");
    println!();
    println!("DESTINATION (choose at most one):");
    println!("    --owner                         Send to provider owner (default)");
    println!("    --target <ALIAS>                Send to a configured target");
    println!("    --chat-id <ID>                  Send directly to a Feishu group chat");
    println!("    --receive-id-type <TYPE> --receive-id <ID>");
    println!();
    println!("CONTENT (repeatable, sent in argument order):");
    println!("    --text <TEXT> | --text-file <PATH> | --quote <EXCERPT> (visible text only)");
    println!("    --post <MARKDOWN> | --post-file <PATH>");
    println!(
        "      (Windows PowerShell: wrap inline --post/--markdown in single quotes '...' or use --post-file so backticks are not escaped)"
    );
    println!("    --markdown <MARKDOWN> | --markdown-file <PATH>");
    println!("    --image <PATH> | --image-file <PATH> | --image-key <KEY>");
    println!("    --file <PATH> | --file-key <KEY>");
    println!("    --card-file <PATH> | --card-json <JSON>");
    println!("    --card-title <TITLE> [--card-text <MARKDOWN>]");
    println!("    [--card-image-file <PATH> | --card-image-key <KEY>] [--card-image-alt <TEXT>]");
    println!("    --video <PATH> | --audio <PATH> (audio file, no voice bubble). --file still detects video.");
    println!("    --progress start|success|failed|cancelled --task-id ID --run-id ID --tool-id ID --tool-name NAME");
    println!(
        "    --progress running|waiting|checking --task-id ID --run-id ID (shared summary budget)"
    );
    println!(
        "    --require-native                Reject degraded formats, including text-only cards"
    );
    println!("    Inspect each receipt. Deferred content is queued, not delivered. Do not resend.");
    println!();
    println!("OPTIONS:");
    println!("    --provider <ID>                 Compatibility form for PROVIDER");
    println!("    --bot-id <APP_ID>               Resolve Feishu provider by bot App ID");
    println!("    --bot-name <NAME>               Resolve exact name; reject ambiguity");
    println!("    --reply-to <MESSAGE_ID>         Reply to an existing message (alias: --reply-to-message-id)");
    println!("    --reply-in-thread               Reply inside the target message's thread (use with --reply-to)");
    println!("    --idempotency-key <KEY>         Stable bundle idempotency key");
    println!("    --follow-up <TEXT>              Attach Feishu P2P follow-up bubble (repeatable, max 3)");
    println!("    --format human|json|json-pretty");
    println!();
    println!("EXAMPLES:");
    println!("    bifrost im send feishu-main --chat-id oc_xxx --post '**Deployed**'");
    println!(
        "    bifrost im send feishu-main --chat-id oc_xxx --reply-to om_xxx --post 'Received'"
    );
    println!("    bifrost im send feishu-main --chat-id oc_xxx --reply-to om_xxx --reply-in-thread --post 'Thread follow-up'");
}

fn guess_image_mime_type(file_name: &str) -> Option<&'static str> {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

fn guess_video_mime_type(file_name: &str) -> Option<&'static str> {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => Some("video/mp4"),
        "mov" => Some("video/quicktime"),
        "webm" => Some("video/webm"),
        _ => None,
    }
}

fn select_provider_interactively(host: &str, port: u16) -> Result<String> {
    let url = api_url(host, port, "/providers");
    let resp = http_get(&url)?;
    let providers = enabled_provider_choices(&resp);

    if providers.is_empty() {
        return Err(bifrost_core::BifrostError::Config(
            "no enabled IM providers found; create one with `bifrost im provider add`".to_string(),
        ));
    }

    if providers.len() == 1 {
        return Ok(providers[0].0.clone());
    }

    if !io::stdin().is_terminal() {
        return Err(bifrost_core::BifrostError::Config(
            "--provider is required when stdin is not interactive".to_string(),
        ));
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    choose_provider_from_reader(&providers, stdin.lock(), stdout.lock())
}

fn ensure_provider_in_body(host: &str, port: u16, body: &mut Value) -> Result<()> {
    if body
        .get("provider_id")
        .and_then(|value| value.as_str())
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Ok(());
    }

    let provider_id = select_provider_interactively(host, port)?;
    ensure_provider_value(body, &provider_id);
    Ok(())
}

fn ensure_provider_value(body: &mut Value, provider_id: &str) {
    if body
        .get("provider_id")
        .and_then(|value| value.as_str())
        .is_none_or(|value| value.trim().is_empty())
    {
        body["provider_id"] = json!(provider_id);
    }
}

fn enabled_provider_choices(resp: &Value) -> Vec<(String, String)> {
    resp.as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["enabled"].as_bool().unwrap_or(false))
        .filter_map(|p| {
            let id = p["id"].as_str()?;
            let display = p["display_name"].as_str().unwrap_or(id);
            Some((id.to_string(), display.to_string()))
        })
        .collect()
}

fn choose_provider_from_reader<R, W>(
    providers: &[(String, String)],
    mut reader: R,
    mut writer: W,
) -> Result<String>
where
    R: io::BufRead,
    W: Write,
{
    writeln!(writer, "Select IM provider:")?;
    for (idx, (id, display)) in providers.iter().enumerate() {
        writeln!(writer, "  {}) {} ({})", idx + 1, display, id)?;
    }
    write!(writer, "Provider [1-{}]: ", providers.len())?;
    writer.flush()?;

    let mut input = String::new();
    reader.read_line(&mut input)?;
    let choice = input.trim().parse::<usize>().map_err(|_| {
        bifrost_core::BifrostError::Config("invalid provider selection".to_string())
    })?;
    let Some((provider_id, _)) = providers.get(choice.saturating_sub(1)) else {
        return Err(bifrost_core::BifrostError::Config(
            "provider selection out of range".to_string(),
        ));
    };

    Ok(provider_id.clone())
}

// ─── Route ───────────────────────────────────────────────────────────────────

fn handle_im_route(host: &str, port: u16, args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str());
    match sub {
        Some("list") => {
            let url = api_url(host, port, "/routes");
            let resp = http_get(&url)?;
            print_route_list(&resp);
            Ok(())
        }
        Some("add") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("route name required".to_string())
            })?;
            let mut body = parse_route_add_args(name, &args[2..])?;
            ensure_provider_in_body(host, port, &mut body)?;
            let url = api_url(host, port, "/routes");
            let resp = http_post(&url, &body)?;
            println!(
                "{} Route '{}' created.",
                "✓".bright_green(),
                resp["id"].as_str().unwrap_or(name)
            );
            Ok(())
        }
        Some("pause") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("route name required".to_string())
            })?;
            let url = api_url(host, port, &format!("/routes/{}/pause", name));
            http_post(&url, &json!({}))?;
            println!("{} Route '{}' paused.", "✓".bright_green(), name);
            Ok(())
        }
        Some("resume") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("route name required".to_string())
            })?;
            let url = api_url(host, port, &format!("/routes/{}/resume", name));
            http_post(&url, &json!({}))?;
            println!("{} Route '{}' resumed.", "✓".bright_green(), name);
            Ok(())
        }
        Some("delete") => {
            let name = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config("route name required".to_string())
            })?;
            let url = api_url(host, port, &format!("/routes/{}", name));
            http_delete(&url)?;
            println!("{} Route '{}' deleted.", "✓".bright_green(), name);
            Ok(())
        }
        _ => {
            eprintln!("Usage: bifrost im route <list|add|pause|resume|delete>");
            Ok(())
        }
    }
}

fn parse_route_add_args(name: &str, args: &[String]) -> Result<Value> {
    let mut body = json!({
        "name": name,
    });
    let mut matcher = json!({});
    let mut action = json!({});

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["provider_id"] = json!(v);
                }
            }
            "--event" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    body["event_type"] = json!(v);
                }
            }
            "--chat-id" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    matcher["chat_ids"] = json!([v]);
                }
            }
            "--user-id" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    matcher["user_ids"] = json!([v]);
                }
            }
            "--keyword" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    matcher["keyword"] = json!(v);
                }
            }
            "--regex" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    matcher["regex"] = json!(v);
                }
            }
            "--script-file" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    action["script_file"] = json!(v);
                    action["type"] = json!("script");
                }
            }
            "--script" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    action["script_text"] = json!(v);
                    action["type"] = json!("script");
                }
            }
            "--reply" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    action["reply_mode"] = json!(v);
                }
            }
            "--timeout-ms" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    if let Ok(n) = v.parse::<u64>() {
                        body["timeout_ms"] = json!(n);
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    if !matcher.as_object().is_none_or(|m| m.is_empty()) {
        body["matcher"] = matcher;
    }
    if !action.as_object().is_none_or(|a| a.is_empty()) {
        body["action"] = action;
    }

    Ok(body)
}

fn print_route_list(resp: &Value) {
    let empty = vec![];
    let routes = resp.as_array().unwrap_or(&empty);
    if routes.is_empty() {
        println!("{}", "No IM routes configured.".dimmed());
        return;
    }

    println!(
        "{:<20} {:<15} {:<18} {:<10} {}",
        "NAME".bold(),
        "PROVIDER".bold(),
        "EVENT".bold(),
        "ENABLED".bold(),
        "MATCHER".bold()
    );
    println!("{}", "─".repeat(80));

    for r in routes {
        let name = r["name"].as_str().unwrap_or("-");
        let provider = r["provider_id"].as_str().unwrap_or("-");
        let event = r["event_type"].as_str().unwrap_or("-");
        let enabled = r["enabled"].as_bool().unwrap_or(false);
        let matcher_summary = summarize_matcher(&r["matcher"]);

        let enabled_str = if enabled {
            "yes".bright_green().to_string()
        } else {
            "no".bright_red().to_string()
        };

        println!(
            "{:<20} {:<15} {:<18} {:<10} {}",
            name, provider, event, enabled_str, matcher_summary
        );
    }
}

fn summarize_matcher(matcher: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(regex) = matcher["regex"].as_str() {
        parts.push(format!("regex:{}", regex));
    }
    if let Some(keyword) = matcher["keyword"].as_str() {
        parts.push(format!("kw:{}", keyword));
    }
    if let Some(chats) = matcher["chat_ids"].as_array() {
        if !chats.is_empty() {
            parts.push(format!("chats:{}", chats.len()));
        }
    }
    if parts.is_empty() {
        "*".to_string()
    } else {
        parts.join(", ")
    }
}

// ─── History ─────────────────────────────────────────────────────────────────

fn handle_im_history(host: &str, port: u16, args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str());
    match sub {
        Some("events") => {
            let url = api_url(host, port, "/history/events");
            let resp = http_get(&url)?;
            print_events(&resp);
            Ok(())
        }
        Some("runs") => {
            let url = api_url(host, port, "/history/runs");
            let resp = http_get(&url)?;
            print_task_runs(&resp);
            Ok(())
        }
        Some("messages") => handle_im_history_messages(host, port, &args[1..]),
        _ => {
            eprintln!("Usage: bifrost im history <events|runs|messages>");
            Ok(())
        }
    }
}

fn print_events(resp: &Value) {
    let empty = vec![];
    let events = resp.as_array().unwrap_or(&empty);
    if events.is_empty() {
        println!("{}", "No recent events.".dimmed());
        return;
    }

    println!(
        "{:<12} {:<15} {:<20} {:<15} {}",
        "EVENT_ID".bold(),
        "PROVIDER".bold(),
        "EVENT_TYPE".bold(),
        "SOURCE".bold(),
        "TIME".bold()
    );
    println!("{}", "─".repeat(75));

    for e in events.iter().take(50) {
        let event_id = e["event_id"]
            .as_str()
            .map(|s| truncate_chars_with_suffix(s, 10, ""))
            .unwrap_or_else(|| "-".to_string());
        let provider = e["provider_id"].as_str().unwrap_or("-");
        let event_type = e["event_type"].as_str().unwrap_or("-");
        let source = e["source"]["chat_id"]
            .as_str()
            .or_else(|| e["source"]["user_id"].as_str())
            .unwrap_or("-");
        let time = e["received_at"]
            .as_i64()
            .map(format_timestamp)
            .unwrap_or_else(|| "-".to_string());

        println!(
            "{:<12} {:<15} {:<20} {:<15} {}",
            event_id, provider, event_type, source, time
        );
    }
}

fn print_task_runs(resp: &Value) {
    let empty = vec![];
    let runs = resp.as_array().unwrap_or(&empty);
    if runs.is_empty() {
        println!("{}", "No task runs found.".dimmed());
        return;
    }

    println!(
        "{:<12} {:<12} {:<10} {:<10} {:<8} {}",
        "RUN_ID".bold(),
        "TRIGGER".bold(),
        "STATUS".bold(),
        "DURATION".bold(),
        "EXIT".bold(),
        "TIME".bold()
    );
    println!("{}", "─".repeat(72));

    for r in runs.iter().take(50) {
        let run_id = r["run_id"]
            .as_str()
            .map(|s| truncate_chars_with_suffix(s, 10, ""))
            .unwrap_or_else(|| "-".to_string());
        let trigger = r["trigger_source"].as_str().unwrap_or("-");
        let status = r["status"].as_str().unwrap_or("-");
        let duration = r["duration_ms"]
            .as_u64()
            .map(|ms| format!("{}ms", ms))
            .unwrap_or_else(|| "-".to_string());
        let exit_code = r["exit_code"]
            .as_i64()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "-".to_string());
        let time = r["started_at"]
            .as_i64()
            .map(format_timestamp)
            .unwrap_or_else(|| "-".to_string());

        let status_colored = match status {
            "success" | "completed" => status.bright_green().to_string(),
            "running" => status.bright_yellow().to_string(),
            "failed" | "error" => status.bright_red().to_string(),
            _ => status.dimmed().to_string(),
        };

        println!(
            "{:<12} {:<12} {:<10} {:<10} {:<8} {}",
            run_id, trigger, status_colored, duration, exit_code, time
        );
    }
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

fn provider_url(host: &str, port: u16, id: &str, suffix: &str) -> String {
    api_url(
        host,
        port,
        &format!("/providers/{}{suffix}", urlencoding::encode(id)),
    )
}

fn api_url(host: &str, port: u16, path: &str) -> String {
    super::client::api_url_with_host(host, port, &format!("/im-gateway{path}"))
}

fn http_get(url: &str) -> Result<Value> {
    debug!(url = %url, "im: GET");
    let agent = bifrost_core::direct_ureq_agent();
    let resp = super::client::authenticated_request(&agent, "GET", url)
        .call()
        .map_err(|e| bifrost_core::BifrostError::Network(format!("HTTP GET failed: {}", e)))?;
    let body_str = resp.into_string().map_err(|e| {
        bifrost_core::BifrostError::Parse(format!("failed to read response: {}", e))
    })?;
    let body: Value = serde_json::from_str(&body_str).map_err(|e| {
        bifrost_core::BifrostError::Parse(format!("failed to parse response: {}", e))
    })?;
    Ok(body)
}

fn http_post(url: &str, body: &Value) -> Result<Value> {
    debug!(url = %url, "im: POST");
    let agent = bifrost_core::direct_ureq_agent();
    let resp = super::client::authenticated_request(&agent, "POST", url)
        .send_json(body)
        .map_err(|e| bifrost_core::BifrostError::Network(format!("HTTP POST failed: {}", e)))?;
    let body_str = resp.into_string().map_err(|e| {
        bifrost_core::BifrostError::Parse(format!("failed to read response: {}", e))
    })?;
    let resp_body: Value = serde_json::from_str(&body_str).map_err(|e| {
        bifrost_core::BifrostError::Parse(format!("failed to parse response: {}", e))
    })?;
    Ok(resp_body)
}

fn http_post_with_status(url: &str, body: &Value) -> Result<(u16, Value)> {
    debug!(url = %url, "im: POST");
    let agent = bifrost_core::direct_ureq_agent();
    let result = super::client::authenticated_request(&agent, "POST", url).send_json(body);
    let (status, response) = match result {
        Ok(response) => (response.status(), response),
        Err(bifrost_core::admin_http::Error::Status(status, response)) => (status, response),
        Err(error) => return Err(im_network_error("HTTP POST failed", error)),
    };
    read_im_json_response(response).map(|body| (status, body))
}

fn http_post_bytes(url: &str, bytes: &[u8], content_type: &str) -> Result<Value> {
    debug!(url = %url, bytes = bytes.len(), "im: POST binary upload");
    let agent = bifrost_core::direct_ureq_agent();
    let request =
        super::client::authenticated_request(&agent, "POST", url).set("Content-Type", content_type);
    let result = request.send_bytes(bytes);
    match result {
        Ok(response) => read_im_json_response(response),
        Err(bifrost_core::admin_http::Error::Status(status, response)) => {
            upload_status_error(status, response)
        }
        Err(error) => Err(im_network_error("IM upload failed", error)),
    }
}
#[rustfmt::skip] fn upload_status_error(status: u16, response: bifrost_core::admin_http::Response) -> Result<Value> { let body = read_im_json_response(response).unwrap_or_else(|_| json!({})); let message = body["error"].as_str().unwrap_or("unknown error"); Err(bifrost_core::BifrostError::Network(format!("IM upload failed with HTTP {status}: {message}"))) }
#[rustfmt::skip] fn im_network_error(context: &str, error: bifrost_core::admin_http::Error) -> bifrost_core::BifrostError { bifrost_core::BifrostError::Network(format!("{context}: {error}")) }
#[rustfmt::skip] fn read_im_json_response(response: bifrost_core::admin_http::Response) -> Result<Value> { let body = response.into_string().map_err(|error| bifrost_core::BifrostError::Parse(format!("failed to read response: {error}")))?; serde_json::from_str(&body).map_err(|error| bifrost_core::BifrostError::Parse(format!("failed to parse response: {error}"))) }
fn http_patch(url: &str, body: &Value) -> Result<Value> {
    debug!(url = %url, "im: PATCH");
    let agent = bifrost_core::direct_ureq_agent();
    let resp = super::client::authenticated_request(&agent, "PATCH", url)
        .send_json(body)
        .map_err(|e| bifrost_core::BifrostError::Network(format!("HTTP PATCH failed: {}", e)))?;
    let body_str = resp.into_string().map_err(|e| {
        bifrost_core::BifrostError::Parse(format!("failed to read response: {}", e))
    })?;
    let resp_body: Value = serde_json::from_str(&body_str).map_err(|e| {
        bifrost_core::BifrostError::Parse(format!("failed to parse response: {}", e))
    })?;
    Ok(resp_body)
}

fn http_delete(url: &str) -> Result<Value> {
    debug!(url = %url, "im: DELETE");
    let agent = bifrost_core::direct_ureq_agent();
    let resp = super::client::authenticated_request(&agent, "DELETE", url)
        .call()
        .map_err(|e| bifrost_core::BifrostError::Network(format!("HTTP DELETE failed: {}", e)))?;
    let text = resp.into_string().unwrap_or_default();
    if text.is_empty() {
        Ok(json!({}))
    } else {
        serde_json::from_str(&text)
            .map_err(|_| bifrost_core::BifrostError::Parse("invalid response".to_string()))
    }
}

#[derive(Debug, thiserror::Error)]
enum ResolveSecretError {
    #[error("environment variable '{0}' not set")]
    Missing(String),
    #[error("failed to read secret file '{path}': {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
}

fn resolve_secret(value: &str) -> std::result::Result<String, ResolveSecretError> {
    if let Some(env_key) = value.strip_prefix("env:") {
        std::env::var(env_key).map_err(|_| ResolveSecretError::Missing(env_key.to_string()))
    } else if let Some(file_path) = value.strip_prefix("file:") {
        fs::read_to_string(file_path)
            .map(|s| s.trim().to_string())
            .map_err(|source| ResolveSecretError::Io {
                path: file_path.to_string(),
                source,
            })
    } else {
        Ok(value.to_string())
    }
}

fn format_timestamp(ts: i64) -> String {
    let secs = if ts > 1_000_000_000_000 {
        ts / 1000
    } else {
        ts
    };
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| ts.to_string())
}

// ─── Messages (message log) ─────────────────────────────────────────────────

fn handle_im_messages(host: &str, port: u16, args: &[String]) -> Result<()> {
    let sub = args.first().map(|s| s.as_str());
    match sub {
        Some("list") => {
            let mut provider: Option<&str> = None;
            let mut direction: Option<&str> = None;
            let mut source: Option<&str> = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--provider" => {
                        provider = args.get(i + 1).map(|s| s.as_str());
                        i += 2;
                    }
                    "--direction" => {
                        direction = args.get(i + 1).map(|s| s.as_str());
                        i += 2;
                    }
                    "--source" => {
                        source = args.get(i + 1).map(|s| s.as_str());
                        i += 2;
                    }
                    _ => i += 1,
                }
            }

            let selected_provider;
            let pid = match provider {
                Some(provider) => provider,
                None => {
                    selected_provider = select_provider_interactively(host, port)?;
                    selected_provider.as_str()
                }
            };

            let mut query_parts = Vec::new();
            if let Some(d) = direction {
                query_parts.push(format!("direction={}", d));
            }
            if let Some(s) = source {
                query_parts.push(format!("source={}", s));
            }
            let query_str = if query_parts.is_empty() {
                String::new()
            } else {
                format!("?{}", query_parts.join("&"))
            };

            let url = provider_url(host, port, pid, &format!("/messages{query_str}"));
            let resp = http_get(&url)?;
            print_message_logs(&resp);
            Ok(())
        }
        Some("clear") => {
            let provider = args.get(1).ok_or_else(|| {
                bifrost_core::BifrostError::Config(
                    "provider id required: bifrost im messages clear <provider-id>".to_string(),
                )
            })?;
            let url = provider_url(host, port, provider, "/messages");
            http_delete(&url)?;
            println!(
                "{} Messages cleared for provider '{}'.",
                "✓".bright_green(),
                provider
            );
            Ok(())
        }
        _ => {
            eprintln!(
                "Usage: bifrost im messages <list|clear> --provider <provider-id> [--direction inbound|outbound] [--source user|bot]"
            );
            Ok(())
        }
    }
}

fn print_message_logs(resp: &Value) {
    let empty = vec![];
    let messages = resp.as_array().unwrap_or(&empty);
    if messages.is_empty() {
        println!("{}", "No message logs found.".dimmed());
        return;
    }

    println!(
        "{:<10} {:<10} {:<10} {:<20} {:<20} {}",
        "ID".bold(),
        "DIR".bold(),
        "STATUS".bold(),
        "TARGET/SENDER".bold(),
        "CONTENT".bold(),
        "TIME".bold(),
    );
    println!("{}", "─".repeat(90));

    for m in messages.iter().take(100) {
        let id = m["id"].as_str().unwrap_or("-");
        let dir = m["direction"].as_str().unwrap_or("-");
        let status = m["status"].as_str().unwrap_or("-");
        let target_or_sender = if dir == "inbound" {
            m["sender_open_id"]
                .as_str()
                .map(|s| {
                    if s.len() > 18 {
                        truncate_chars_with_suffix(s, 15, "...")
                    } else {
                        s.to_string()
                    }
                })
                .unwrap_or_else(|| "-".to_string())
        } else {
            m["target_name"]
                .as_str()
                .unwrap_or(m["target_id"].as_str().unwrap_or("-"))
                .to_string()
        };
        let content = m["content_preview"]
            .as_str()
            .map(|s| {
                if s.len() > 18 {
                    truncate_chars_with_suffix(s, 15, "...")
                } else {
                    s.to_string()
                }
            })
            .unwrap_or_else(|| "-".to_string());
        let time = m["timestamp"]
            .as_i64()
            .map(format_timestamp)
            .unwrap_or_else(|| "-".to_string());

        let dir_colored = match dir {
            "inbound" => "← IN".bright_cyan().to_string(),
            "outbound" => "→ OUT".bright_yellow().to_string(),
            _ => dir.to_string(),
        };
        let status_colored = match status {
            "success" => "✓".bright_green().to_string(),
            "failed" => "✗".bright_red().to_string(),
            "rejected" => "⊘".bright_red().to_string(),
            "recalled" => "↩".bright_yellow().to_string(),
            _ => status.to_string(),
        };

        println!(
            "{:<10} {:<10} {:<10} {:<20} {:<20} {}",
            id, dir_colored, status_colored, target_or_sender, content, time
        );
    }

    println!("{}", format!("Total: {} messages", messages.len()).dimmed());
}

fn print_im_help() {
    println!(
        "{}",
        "bifrost im - IM Gateway management commands"
            .bright_white()
            .bold()
    );
    println!();
    println!("{}", "USAGE:".bright_yellow());
    println!("    bifrost im <SUBCOMMAND>");
    println!();
    println!("{}", "SUBCOMMANDS:".bright_yellow());
    println!("    provider      Manage IM providers (feishu, wechat, webhook) & inspect scopes");
    println!("    target        Manage message targets (groups, users)");
    println!(
        "    send          Send a message to a target (supports --reply-to / --reply-in-thread)"
    );
    println!(
        "    recall        Recall a bot-sent Feishu message (self-bot safety guard by default)"
    );
    println!("    edit          Edit a sent Feishu text/post message or interactive card");
    println!("    reaction      Add, list, or delete emoji reactions on a Feishu message");
    println!("    read          Fetch one remote Feishu message (with merge_forward expansion)");
    println!("    pin           Pin, unpin, or list pinned messages in a Feishu chat");
    println!("    chat          List bot chats, inspect chat info, or list/check chat members");
    println!("    media         Download image/file resources from a Feishu message to disk");
    println!("    forward       Forward a single message, merged messages, or a thread");
    println!("    route         Manage event routes (message → script)");
    println!("    schedule      Manage scheduled tasks");
    println!("    owner-grants  List, revoke, or clear Owner authorization grants");
    println!(
        "    security      Manage Manager security permissions, Owner binding, approvals & audit logs"
    );
    println!(
        "    history       View event/run history or fetch remote Feishu chat/thread messages"
    );
    println!(
        "    messages      View and manage LOCAL gateway message logs (not remote Feishu history)"
    );
    println!();
    println!("{}", "EXAMPLES:".bright_yellow());
    println!("    bifrost im provider list");
    println!("    bifrost im provider add feishu-main --type feishu --runner traex");
    println!("    bifrost im provider add weixin-main --type weixin --runner codex");
    println!("    bifrost im provider add feishu-main --type feishu --app-id cli_xxx --secret env:FEISHU_APP_SECRET --owner-open-id ou_xxx --runner 'Claude Code'");
    println!("    bifrost im provider get feishu-main --json");
    println!("    bifrost im provider update feishu-main --security-mode workspace_scoped --workspace-allowed-path /path/to/repo");
    println!("    bifrost im provider update feishu-main --security-mode strict_application --owner-auth true --non-owner-dm-policy create_group");
    println!("    bifrost im provider enable feishu-main");
    println!("    bifrost im provider disable feishu-main");
    println!("    bifrost im security status --provider feishu-main");
    println!("    bifrost im security configure management --provider feishu-main --ttl 900");
    println!("    bifrost im security configure development --provider feishu-main --project demo-app --ttl 600");
    println!("    bifrost im security bind <PAIRING_ID> --provider feishu-main");
    println!("    bifrost im security pending --provider feishu-main");
    println!("    bifrost im security approve <APPROVAL_ID> --provider feishu-main");
    println!("    bifrost im security revoke --provider feishu-main");
    println!("    bifrost im security audit --provider feishu-main --limit 20");
    println!("    bifrost im provider capabilities feishu-main --format json-pretty");
    println!("    bifrost im target add oncall --provider feishu-main --receive-id-type chat_id --receive-id oc_xxx");
    println!("    bifrost im send weixin-main --text 'hello owner'");
    println!("    bifrost im send feishu-main --markdown-file ./report.md");
    println!("    bifrost im send feishu-main --target oncall --card-file ./card.json");
    println!("    bifrost im send feishu-main --chat-id oc_xxx --markdown '**done**' --image ./chart.png --file ./report.pdf");
    println!("    bifrost im route add deploy --provider feishu-main --event message.receive --regex '^/deploy' --script-file ./deploy.sh");
    println!("    bifrost im schedule add health --target oncall --cron '*/5 * * * *' --script-file ./check.sh");
    println!("    bifrost im schedule add agent-daily --target oncall --cron '0 9 * * *' --agent-prompt 'Summarize traffic' --agent-runner-id codex --agent-model gpt-5 --agent-reasoning-effort high");
    println!("    bifrost im messages list --provider feishu-main --direction inbound");
    println!("    bifrost im messages clear feishu-main");
}

#[cfg(test)]
mod ops_tests;
#[cfg(test)]
mod tests;
