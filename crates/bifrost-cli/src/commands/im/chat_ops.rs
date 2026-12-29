use colored::Colorize;
use serde_json::json;

use bifrost_core::{text::truncate_chars_with_suffix, BifrostError, Result};

use super::message_ops::{
    ensure_http_ok, http_request_json_with_status, print_formatted_json,
    resolve_feishu_provider_id, validate_output_format,
};
use super::{api_url, format_timestamp};

const DEFAULT_HISTORY_LIMIT: usize = 20;
const MAX_HISTORY_LIMIT: usize = 100;

fn require_flag_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str> {
    args.get(index + 1)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BifrostError::Config(format!("{flag} requires a value")))
}

// ─── History Messages (Remote Feishu API) ────────────────────────────────────

pub(super) fn handle_im_history_messages(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut chat_id: Option<String> = None;
    let mut thread_id: Option<String> = None;
    let mut limit: usize = DEFAULT_HISTORY_LIMIT;
    let mut since: Option<String> = None;
    let mut until: Option<String> = None;
    let mut sort: Option<String> = None;
    let mut page_token: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--chat-id" => {
                chat_id = Some(require_flag_value(args, i, "--chat-id")?.to_string());
                i += 2;
            }
            "--thread-id" => {
                thread_id = Some(require_flag_value(args, i, "--thread-id")?.to_string());
                i += 2;
            }
            "--limit" => {
                let raw = require_flag_value(args, i, "--limit")?;
                limit = raw.parse::<usize>().map_err(|_| {
                    BifrostError::Config(format!(
                        "invalid --limit '{raw}': must be 1..={MAX_HISTORY_LIMIT}"
                    ))
                })?;
                i += 2;
            }
            "--since" => {
                since = Some(require_flag_value(args, i, "--since")?.to_string());
                i += 2;
            }
            "--until" => {
                until = Some(require_flag_value(args, i, "--until")?.to_string());
                i += 2;
            }
            "--sort" => {
                sort = Some(require_flag_value(args, i, "--sort")?.to_string());
                i += 2;
            }
            "--page-token" => {
                page_token = Some(require_flag_value(args, i, "--page-token")?.to_string());
                i += 2;
            }
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other => {
                return Err(BifrostError::Config(format!(
                    "unknown im history messages option '{other}'"
                )));
            }
        }
    }
    validate_output_format(&format)?;
    if chat_id.is_some() == thread_id.is_some() {
        return Err(BifrostError::Config(
            "specify exactly one of --chat-id <CHAT_ID> or --thread-id <THREAD_ID>".to_string(),
        ));
    }
    if limit == 0 || limit > MAX_HISTORY_LIMIT {
        return Err(BifrostError::Config(format!(
            "--limit must be between 1 and {MAX_HISTORY_LIMIT}, got {limit}"
        )));
    }
    if let Some(ref s) = sort {
        if !matches!(s.as_str(), "asc" | "desc") {
            return Err(BifrostError::Config(format!(
                "--sort must be 'asc' or 'desc', got '{s}'"
            )));
        }
    }

    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let mut query = vec![
        format!("provider_id={}", urlencoding::encode(&provider_id)),
        format!("limit={limit}"),
    ];
    if let Some(ref s) = since {
        query.push(format!("since={}", urlencoding::encode(s)));
    }
    if let Some(ref u) = until {
        query.push(format!("until={}", urlencoding::encode(u)));
    }
    if let Some(ref s) = sort {
        query.push(format!("sort={}", urlencoding::encode(s)));
    }
    if let Some(ref pt) = page_token {
        query.push(format!("page_token={}", urlencoding::encode(pt)));
    }

    let path = if let Some(cid) = chat_id {
        format!(
            "/chats/{}/messages?{}",
            urlencoding::encode(&cid),
            query.join("&")
        )
    } else {
        let tid = thread_id.unwrap();
        format!(
            "/threads/{}/messages?{}",
            urlencoding::encode(&tid),
            query.join("&")
        )
    };
    let url = api_url(host, port, &path);
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im history messages")?;
    if !print_formatted_json(&resp, &format)? {
        let msgs = resp["messages"].as_array().cloned().unwrap_or_default();
        if msgs.is_empty() {
            println!("{}", "No remote messages found.".dimmed());
            return Ok(());
        }
        println!(
            "{:<22} {:<10} {:<14} {:<19} {}",
            "MESSAGE_ID".bold(),
            "TYPE".bold(),
            "SENDER".bold(),
            "TIME".bold(),
            "TEXT".bold()
        );
        println!("{}", "─".repeat(95));
        for msg in &msgs {
            let mid = msg["message_id"].as_str().unwrap_or("-");
            let mtype = msg["msg_type"].as_str().unwrap_or("-");
            let sender = msg["sender_id"].as_str().unwrap_or("-");
            let ts = msg["create_time"]
                .as_i64()
                .map(format_timestamp)
                .unwrap_or_else(|| "-".to_string());
            let raw_text = msg["text"].as_str().unwrap_or("").replace('\n', " ");
            let preview = if raw_text.chars().count() > 40 {
                truncate_chars_with_suffix(&raw_text, 37, "...")
            } else {
                raw_text
            };
            println!(
                "{:<22} {:<10} {:<14} {:<19} {}",
                truncate_chars_with_suffix(mid, 21, ""),
                mtype,
                truncate_chars_with_suffix(sender, 13, ""),
                ts,
                preview
            );
        }
        if resp["has_more"].as_bool().unwrap_or(false) {
            if let Some(pt) = resp["page_token"].as_str() {
                println!("{}", format!("has_more=true page_token={pt}").dimmed());
            }
        }
    }
    Ok(())
}

// ─── Pin ─────────────────────────────────────────────────────────────────────

pub(super) fn handle_im_pin(host: &str, port: u16, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("add") => handle_im_pin_add(host, port, &args[1..]),
        Some("delete") => handle_im_pin_delete(host, port, &args[1..]),
        Some("list") => handle_im_pin_list(host, port, &args[1..]),
        _ => Err(BifrostError::Config(
            "Usage: bifrost im pin <add|delete|list> [OPTIONS]".to_string(),
        )),
    }
}

fn handle_im_pin_add(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im pin add option '{other}'"
                )));
            }
            positional => {
                if message_id.is_some() {
                    return Err(BifrostError::Config(format!(
                        "unexpected extra argument '{positional}'"
                    )));
                }
                message_id = Some(positional.to_string());
                i += 1;
            }
        }
    }
    validate_output_format(&format)?;
    let message_id = message_id.ok_or_else(|| {
        BifrostError::Config("message_id is required: bifrost im pin add <MESSAGE_ID>".to_string())
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let url = api_url(host, port, "/pins");
    let payload = json!({
        "provider_id": provider_id,
        "message_id": message_id,
    });
    let (status, resp) = http_request_json_with_status("POST", &url, Some(&payload))?;
    ensure_http_ok(status, &resp, &format, "im pin add")?;
    if !print_formatted_json(&resp, &format)? {
        println!(
            "{} Pinned message '{}' (provider={}).",
            "✓".bright_green(),
            message_id,
            provider_id
        );
    }
    Ok(())
}

fn handle_im_pin_delete(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im pin delete option '{other}'"
                )));
            }
            positional => {
                if message_id.is_some() {
                    return Err(BifrostError::Config(format!(
                        "unexpected extra argument '{positional}'"
                    )));
                }
                message_id = Some(positional.to_string());
                i += 1;
            }
        }
    }
    validate_output_format(&format)?;
    let message_id = message_id.ok_or_else(|| {
        BifrostError::Config(
            "message_id is required: bifrost im pin delete <MESSAGE_ID>".to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let url = api_url(
        host,
        port,
        &format!(
            "/pins/{}?provider_id={}",
            urlencoding::encode(&message_id),
            urlencoding::encode(&provider_id)
        ),
    );
    let (status, resp) = http_request_json_with_status("DELETE", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im pin delete")?;
    if !print_formatted_json(&resp, &format)? {
        println!(
            "{} Unpinned message '{}' (provider={}).",
            "✓".bright_green(),
            message_id,
            provider_id
        );
    }
    Ok(())
}

fn handle_im_pin_list(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut chat_id: Option<String> = None;
    let mut page_size: Option<usize> = None;
    let mut page_token: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--chat-id" => {
                chat_id = Some(require_flag_value(args, i, "--chat-id")?.to_string());
                i += 2;
            }
            "--page-size" => {
                let raw = require_flag_value(args, i, "--page-size")?;
                page_size =
                    Some(raw.parse::<usize>().map_err(|_| {
                        BifrostError::Config(format!("invalid --page-size '{raw}'"))
                    })?);
                i += 2;
            }
            "--page-token" => {
                page_token = Some(require_flag_value(args, i, "--page-token")?.to_string());
                i += 2;
            }
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other => {
                return Err(BifrostError::Config(format!(
                    "unknown im pin list option '{other}'"
                )));
            }
        }
    }
    validate_output_format(&format)?;
    let chat_id = chat_id.ok_or_else(|| {
        BifrostError::Config(
            "--chat-id <CHAT_ID> is required: bifrost im pin list --chat-id <CHAT_ID>".to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let mut query = vec![
        format!("provider_id={}", urlencoding::encode(&provider_id)),
        format!("chat_id={}", urlencoding::encode(&chat_id)),
    ];
    if let Some(size) = page_size {
        query.push(format!("page_size={size}"));
    }
    if let Some(ref pt) = page_token {
        query.push(format!("page_token={}", urlencoding::encode(pt)));
    }
    let url = api_url(host, port, &format!("/pins?{}", query.join("&")));
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im pin list")?;
    if !print_formatted_json(&resp, &format)? {
        let items = resp["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            println!("{}", "No pinned messages found.".dimmed());
            return Ok(());
        }
        println!(
            "{:<26} {:<22} {}",
            "MESSAGE_ID".bold(),
            "OPERATOR_ID".bold(),
            "CREATE_TIME".bold()
        );
        println!("{}", "─".repeat(68));
        for item in &items {
            println!(
                "{:<26} {:<22} {}",
                item["message_id"].as_str().unwrap_or("-"),
                item["operator_id"].as_str().unwrap_or("-"),
                item["create_time"].as_str().unwrap_or("-"),
            );
        }
    }
    Ok(())
}

// ─── Chat ────────────────────────────────────────────────────────────────────

pub(super) fn handle_im_chat(host: &str, port: u16, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("list") => handle_im_chat_list(host, port, &args[1..]),
        Some("info") => handle_im_chat_info(host, port, &args[1..]),
        Some("members") => handle_im_chat_members(host, port, &args[1..]),
        _ => Err(BifrostError::Config(
            "Usage: bifrost im chat <list|info|members> [OPTIONS]".to_string(),
        )),
    }
}

fn handle_im_chat_list(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut page_size: Option<usize> = None;
    let mut page_token: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--page-size" => {
                let raw = require_flag_value(args, i, "--page-size")?;
                page_size =
                    Some(raw.parse::<usize>().map_err(|_| {
                        BifrostError::Config(format!("invalid --page-size '{raw}'"))
                    })?);
                i += 2;
            }
            "--page-token" => {
                page_token = Some(require_flag_value(args, i, "--page-token")?.to_string());
                i += 2;
            }
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other => {
                return Err(BifrostError::Config(format!(
                    "unknown im chat list option '{other}'"
                )));
            }
        }
    }
    validate_output_format(&format)?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let mut query = vec![format!("provider_id={}", urlencoding::encode(&provider_id))];
    if let Some(size) = page_size {
        query.push(format!("page_size={size}"));
    }
    if let Some(ref pt) = page_token {
        query.push(format!("page_token={}", urlencoding::encode(pt)));
    }
    let url = api_url(host, port, &format!("/chats?{}", query.join("&")));
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im chat list")?;
    if !print_formatted_json(&resp, &format)? {
        let items = resp["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            println!("{}", "No chats found.".dimmed());
            return Ok(());
        }
        println!(
            "{:<36} {:<24} {}",
            "CHAT_ID".bold(),
            "NAME".bold(),
            "EXTERNAL".bold()
        );
        println!("{}", "─".repeat(72));
        for item in &items {
            println!(
                "{:<36} {:<24} {}",
                item["chat_id"].as_str().unwrap_or("-"),
                item["name"].as_str().unwrap_or("-"),
                item["external"].as_bool().unwrap_or(false),
            );
        }
    }
    Ok(())
}

fn handle_im_chat_info(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut chat_id: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im chat info option '{other}'"
                )));
            }
            positional => {
                if chat_id.is_some() {
                    return Err(BifrostError::Config(format!(
                        "unexpected extra argument '{positional}'"
                    )));
                }
                chat_id = Some(positional.to_string());
                i += 1;
            }
        }
    }
    validate_output_format(&format)?;
    let chat_id = chat_id.ok_or_else(|| {
        BifrostError::Config("chat_id is required: bifrost im chat info <CHAT_ID>".to_string())
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let url = api_url(
        host,
        port,
        &format!(
            "/chats/{}?provider_id={}",
            urlencoding::encode(&chat_id),
            urlencoding::encode(&provider_id)
        ),
    );
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im chat info")?;
    if !print_formatted_json(&resp, &format)? {
        let chat = &resp["chat"];
        println!(
            "{} {}",
            "Chat:".bold(),
            chat["chat_id"].as_str().unwrap_or(&chat_id)
        );
        println!(
            "  Name:               {}",
            chat["name"].as_str().unwrap_or("-")
        );
        println!(
            "  Mode:               {}",
            chat["chat_mode"].as_str().unwrap_or("-")
        );
        println!(
            "  Group Message Type: {}",
            chat["group_message_type"].as_str().unwrap_or("-")
        );
        println!(
            "  External:           {}",
            chat["external"].as_bool().unwrap_or(false)
        );
    }
    Ok(())
}

fn handle_im_chat_members(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut chat_id: Option<String> = None;
    let mut limit: usize = 100;
    let mut contains: Option<String> = None;
    let mut page_token: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--limit" => {
                let raw = require_flag_value(args, i, "--limit")?;
                limit = raw
                    .parse::<usize>()
                    .map_err(|_| BifrostError::Config(format!("invalid --limit '{raw}'")))?;
                i += 2;
            }
            "--contains" => {
                contains = Some(require_flag_value(args, i, "--contains")?.to_string());
                i += 2;
            }
            "--page-token" => {
                page_token = Some(require_flag_value(args, i, "--page-token")?.to_string());
                i += 2;
            }
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im chat members option '{other}'"
                )));
            }
            positional => {
                if chat_id.is_some() {
                    return Err(BifrostError::Config(format!(
                        "unexpected extra argument '{positional}'"
                    )));
                }
                chat_id = Some(positional.to_string());
                i += 1;
            }
        }
    }
    validate_output_format(&format)?;
    let chat_id = chat_id.ok_or_else(|| {
        BifrostError::Config(
            "chat_id is required: bifrost im chat members <CHAT_ID> [--limit 100] [--contains <OPEN_ID>]"
                .to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let mut query = vec![
        format!("provider_id={}", urlencoding::encode(&provider_id)),
        format!("limit={limit}"),
    ];
    if let Some(ref open_id) = contains {
        query.push(format!("contains={}", urlencoding::encode(open_id)));
    }
    if let Some(ref pt) = page_token {
        query.push(format!("page_token={}", urlencoding::encode(pt)));
    }
    let url = api_url(
        host,
        port,
        &format!(
            "/chats/{}/members?{}",
            urlencoding::encode(&chat_id),
            query.join("&")
        ),
    );
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im chat members")?;
    if !print_formatted_json(&resp, &format)? {
        if let Some(ref target) = contains {
            println!(
                "contains {}: {}",
                target,
                resp["is_member"].as_bool().unwrap_or(false)
            );
        }
        let items = resp["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            println!("{}", "No members returned.".dimmed());
            return Ok(());
        }
        println!("{:<36} {}", "MEMBER_ID".bold(), "NAME".bold());
        println!("{}", "─".repeat(60));
        for item in &items {
            println!(
                "{:<36} {}",
                item["member_id"].as_str().unwrap_or("-"),
                item["name"].as_str().unwrap_or("-")
            );
        }
    }
    Ok(())
}

// ─── Provider Scopes ─────────────────────────────────────────────────────────

pub(super) fn handle_im_provider_scopes(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut provider_id: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            "--provider" => {
                provider_id = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im provider scopes option '{other}'"
                )));
            }
            positional => {
                if provider_id.is_some() {
                    return Err(BifrostError::Config(format!(
                        "unexpected extra argument '{positional}'"
                    )));
                }
                provider_id = Some(positional.to_string());
                i += 1;
            }
        }
    }
    validate_output_format(&format)?;
    let provider_id = resolve_feishu_provider_id(host, port, provider_id.as_deref())?;
    let url = api_url(
        host,
        port,
        &format!("/providers/{}/scopes", urlencoding::encode(&provider_id)),
    );
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im provider scopes")?;
    if !print_formatted_json(&resp, &format)? {
        let granted = resp["granted"].as_array().cloned().unwrap_or_default();
        let ungranted = resp["ungranted"].as_array().cloned().unwrap_or_default();
        println!(
            "{} '{}' (app_id={})",
            "Provider Scopes:".bold(),
            provider_id,
            resp["app_id"].as_str().unwrap_or("-")
        );
        println!("  {} ({}):", "Granted".bright_green().bold(), granted.len());
        for item in &granted {
            println!("    ✓ {}", item["scope_name"].as_str().unwrap_or("-"));
        }
        println!(
            "  {} ({}):",
            "Ungranted".bright_yellow().bold(),
            ungranted.len()
        );
        for item in &ungranted {
            println!("    ✗ {}", item["scope_name"].as_str().unwrap_or("-"));
        }
        if resp["create_group_scope_required"]
            .as_bool()
            .unwrap_or(false)
            && !resp["create_group_scope_granted"]
                .as_bool()
                .unwrap_or(false)
        {
            println!(
                "  {} non_owner_dm_policy=create_group requires Feishu scope 'im:chat:create' or 'im:chat'.",
                "!".bright_yellow().bold()
            );
        }
    }
    Ok(())
}
