use std::fs;
use std::io::Read as _;
use std::path::Path;

use colored::Colorize;
use serde_json::{json, Value};

use bifrost_core::{BifrostError, Result};

use super::{api_url, format_timestamp, http_get, im_json_error, read_im_json_response};

pub(super) fn validate_output_format(format: &str) -> Result<()> {
    if matches!(format, "human" | "json" | "json-pretty") {
        Ok(())
    } else {
        Err(BifrostError::Config(
            "--format must be one of: human, json, json-pretty".to_string(),
        ))
    }
}

pub(super) fn print_formatted_json(value: &Value, format: &str) -> Result<bool> {
    match format {
        "json" => {
            println!("{}", serde_json::to_string(value).map_err(im_json_error)?);
            Ok(true)
        }
        "json-pretty" => {
            println!(
                "{}",
                serde_json::to_string_pretty(value).map_err(im_json_error)?
            );
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(super) fn resolve_feishu_provider_id(
    host: &str,
    port: u16,
    explicit: Option<&str>,
) -> Result<String> {
    if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(id.to_string());
    }
    let url = api_url(host, port, "/providers");
    let resp = http_get(&url)?;
    let candidates: Vec<String> = resp
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| {
            p["enabled"].as_bool().unwrap_or(false)
                && p["provider_type"]
                    .as_str()
                    .is_some_and(|t| t.eq_ignore_ascii_case("feishu"))
        })
        .filter_map(|p| p["id"].as_str().map(ToString::to_string))
        .collect();
    match candidates.len() {
        0 => Err(BifrostError::Config(
            "no enabled Feishu IM provider found; specify --provider <ID> or add one with `bifrost im provider add`"
                .to_string(),
        )),
        1 => Ok(candidates.into_iter().next().unwrap()),
        _ => Err(BifrostError::Config(format!(
            "multiple enabled Feishu IM providers found ({}); specify --provider <ID>",
            candidates.join(", ")
        ))),
    }
}

pub(super) fn http_request_json_with_status(
    method: &str,
    url: &str,
    body: Option<&Value>,
) -> Result<(u16, Value)> {
    let agent = bifrost_core::direct_ureq_agent();
    let req = crate::commands::client::authenticated_request(&agent, method, url);
    let result = match body {
        Some(payload) => req.send_json(payload),
        None => req.call(),
    };
    let (status, response) = match result {
        Ok(resp) => (resp.status(), resp),
        Err(bifrost_core::admin_http::Error::Status(status, resp)) => (status, resp),
        Err(error) => {
            return Err(BifrostError::Network(format!(
                "HTTP {method} failed: {error}"
            )));
        }
    };
    let parsed = read_im_json_response(response).unwrap_or_else(|_| json!({}));
    Ok((status, parsed))
}

pub(super) fn ensure_http_ok(status: u16, resp: &Value, format: &str, op: &str) -> Result<()> {
    if (200..300).contains(&status) {
        return Ok(());
    }
    if matches!(format, "json" | "json-pretty") {
        let _ = print_formatted_json(resp, format);
    }
    let message = resp["error"]
        .as_str()
        .or_else(|| resp["message"].as_str())
        .unwrap_or("request failed");
    Err(BifrostError::Network(format!(
        "{op} failed (HTTP {status}): {message}"
    )))
}

fn require_flag_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str> {
    args.get(index + 1)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| BifrostError::Config(format!("{flag} requires a value")))
}

// ─── Recall ──────────────────────────────────────────────────────────────────

pub(super) fn handle_im_recall(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut allow_non_self = false;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--allow-non-self" => {
                allow_non_self = true;
                i += 1;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im recall option '{other}'"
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
            "message_id is required: bifrost im recall <MESSAGE_ID> [--provider <ID>] [--allow-non-self] [--format human|json|json-pretty]"
                .to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let mut query = vec![format!("provider_id={}", urlencoding::encode(&provider_id))];
    if allow_non_self {
        query.push("allow_non_self=true".to_string());
    }
    let url = api_url(
        host,
        port,
        &format!(
            "/messages/{}?{}",
            urlencoding::encode(&message_id),
            query.join("&")
        ),
    );
    let (status, resp) = http_request_json_with_status("DELETE", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im recall")?;
    if !print_formatted_json(&resp, &format)? {
        println!(
            "{} Recalled message '{}' (provider={}, verified_sender={}).",
            "✓".bright_green(),
            message_id,
            provider_id,
            resp["verified_sender"].as_str().unwrap_or("self_bot")
        );
    }
    Ok(())
}

// ─── Edit ────────────────────────────────────────────────────────────────────

pub(super) fn handle_im_edit(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();
    let mut kind: Option<&'static str> = None;
    let mut text: Option<String> = None;
    let mut card: Option<Value> = None;

    let mut set_kind = |new_kind: &'static str| -> Result<()> {
        if kind.is_some() {
            return Err(BifrostError::Config(
                "choose exactly one content option: --text, --post, --post-file, --card-file, or --card-json"
                    .to_string(),
            ));
        }
        kind = Some(new_kind);
        Ok(())
    };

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
            "--text" => {
                set_kind("text")?;
                text = Some(require_flag_value(args, i, "--text")?.to_string());
                i += 2;
            }
            "--post" => {
                set_kind("post")?;
                text = Some(require_flag_value(args, i, "--post")?.to_string());
                i += 2;
            }
            "--post-file" => {
                set_kind("post")?;
                let path = require_flag_value(args, i, "--post-file")?;
                let content = fs::read_to_string(path).map_err(|e| {
                    BifrostError::Config(format!("failed to read --post-file '{path}': {e}"))
                })?;
                text = Some(content);
                i += 2;
            }
            "--card-file" => {
                set_kind("card")?;
                let path = require_flag_value(args, i, "--card-file")?;
                let raw = fs::read_to_string(path).map_err(|e| {
                    BifrostError::Config(format!("failed to read --card-file '{path}': {e}"))
                })?;
                let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
                    BifrostError::Config(format!("invalid JSON in --card-file '{path}': {e}"))
                })?;
                card = Some(parsed);
                i += 2;
            }
            "--card-json" => {
                set_kind("card")?;
                let raw = require_flag_value(args, i, "--card-json")?;
                let parsed: Value = serde_json::from_str(raw)
                    .map_err(|e| BifrostError::Config(format!("invalid --card-json: {e}")))?;
                card = Some(parsed);
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im edit option '{other}'"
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
            "message_id is required: bifrost im edit <MESSAGE_ID> (--text <TEXT> | --post <MD> | --post-file <PATH> | --card-file <PATH> | --card-json <JSON>)"
                .to_string(),
        )
    })?;
    let kind = kind.ok_or_else(|| {
        BifrostError::Config(
            "one of --text, --post, --post-file, --card-file, or --card-json is required"
                .to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let mut payload = json!({
        "provider_id": provider_id,
        "kind": kind,
    });
    if let Some(t) = text {
        payload["text"] = json!(t);
    }
    if let Some(c) = card {
        payload["card"] = c;
    }

    let url = api_url(
        host,
        port,
        &format!("/messages/{}", urlencoding::encode(&message_id)),
    );
    let (status, resp) = http_request_json_with_status("PATCH", &url, Some(&payload))?;
    ensure_http_ok(status, &resp, &format, "im edit")?;
    if !print_formatted_json(&resp, &format)? {
        println!(
            "{} Updated message '{}' (kind={}, provider={}).",
            "✓".bright_green(),
            message_id,
            kind,
            provider_id
        );
    }
    Ok(())
}

// ─── Reaction ────────────────────────────────────────────────────────────────

pub(super) fn handle_im_reaction(host: &str, port: u16, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("add") => handle_im_reaction_add(host, port, &args[1..]),
        Some("list") => handle_im_reaction_list(host, port, &args[1..]),
        Some("delete") => handle_im_reaction_delete(host, port, &args[1..]),
        _ => Err(BifrostError::Config(
            "Usage: bifrost im reaction <add|list|delete> <MESSAGE_ID> [OPTIONS]".to_string(),
        )),
    }
}

fn handle_im_reaction_add(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut emoji: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--emoji" => {
                emoji = Some(require_flag_value(args, i, "--emoji")?.to_string());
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
                    "unknown im reaction add option '{other}'"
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
            "message_id is required: bifrost im reaction add <MESSAGE_ID> --emoji <EMOJI>"
                .to_string(),
        )
    })?;
    let emoji = emoji.ok_or_else(|| {
        BifrostError::Config(
            "--emoji <EMOJI> is required (e.g. EYES, OK, DONE, THUMBSUP)".to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let url = api_url(
        host,
        port,
        &format!("/messages/{}/reactions", urlencoding::encode(&message_id)),
    );
    let payload = json!({
        "provider_id": provider_id,
        "emoji_type": emoji,
    });
    let (status, resp) = http_request_json_with_status("POST", &url, Some(&payload))?;
    ensure_http_ok(status, &resp, &format, "im reaction add")?;
    if !print_formatted_json(&resp, &format)? {
        println!(
            "{} Added reaction '{}' to '{}' (reaction_id={}).",
            "✓".bright_green(),
            emoji,
            message_id,
            resp["reaction_id"].as_str().unwrap_or("-")
        );
    }
    Ok(())
}

fn handle_im_reaction_list(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut emoji: Option<String> = None;
    let mut self_only = false;
    let mut page_size: Option<usize> = None;
    let mut page_token: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--emoji" => {
                emoji = Some(require_flag_value(args, i, "--emoji")?.to_string());
                i += 2;
            }
            "--self-only" => {
                self_only = true;
                i += 1;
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
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im reaction list option '{other}'"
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
            "message_id is required: bifrost im reaction list <MESSAGE_ID> [--emoji <EMOJI>] [--self-only]"
                .to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let mut query = vec![format!("provider_id={}", urlencoding::encode(&provider_id))];
    if let Some(ref e) = emoji {
        query.push(format!("emoji={}", urlencoding::encode(e)));
    }
    if self_only {
        query.push("self_only=true".to_string());
    }
    if let Some(size) = page_size {
        query.push(format!("page_size={size}"));
    }
    if let Some(ref pt) = page_token {
        query.push(format!("page_token={}", urlencoding::encode(pt)));
    }
    let url = api_url(
        host,
        port,
        &format!(
            "/messages/{}/reactions?{}",
            urlencoding::encode(&message_id),
            query.join("&")
        ),
    );
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im reaction list")?;
    if !print_formatted_json(&resp, &format)? {
        let items = resp["items"].as_array().cloned().unwrap_or_default();
        if items.is_empty() {
            println!("{}", "No reactions found.".dimmed());
            return Ok(());
        }
        println!(
            "{:<22} {:<16} {:<10} {}",
            "REACTION_ID".bold(),
            "EMOJI".bold(),
            "OP_TYPE".bold(),
            "OPERATOR_ID".bold()
        );
        println!("{}", "─".repeat(72));
        for item in &items {
            println!(
                "{:<22} {:<16} {:<10} {}",
                item["reaction_id"].as_str().unwrap_or("-"),
                item["emoji_type"].as_str().unwrap_or("-"),
                item["operator_type"].as_str().unwrap_or("-"),
                item["operator_id"].as_str().unwrap_or("-"),
            );
        }
    }
    Ok(())
}

fn handle_im_reaction_delete(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut reaction_id: Option<String> = None;
    let mut emoji: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--reaction-id" => {
                reaction_id = Some(require_flag_value(args, i, "--reaction-id")?.to_string());
                i += 2;
            }
            "--emoji" => {
                emoji = Some(require_flag_value(args, i, "--emoji")?.to_string());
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
                    "unknown im reaction delete option '{other}'"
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
            "message_id is required: bifrost im reaction delete <MESSAGE_ID> (--reaction-id <RID> | --emoji <EMOJI>)"
                .to_string(),
        )
    })?;
    if reaction_id.is_some() == emoji.is_some() {
        return Err(BifrostError::Config(
            "specify exactly one of --reaction-id <RID> or --emoji <EMOJI>".to_string(),
        ));
    }
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let url = if let Some(ref rid) = reaction_id {
        api_url(
            host,
            port,
            &format!(
                "/messages/{}/reactions/{}?provider_id={}",
                urlencoding::encode(&message_id),
                urlencoding::encode(rid),
                urlencoding::encode(&provider_id)
            ),
        )
    } else {
        let emoji_val = emoji.as_deref().unwrap_or_default();
        api_url(
            host,
            port,
            &format!(
                "/messages/{}/reactions?provider_id={}&emoji={}",
                urlencoding::encode(&message_id),
                urlencoding::encode(&provider_id),
                urlencoding::encode(emoji_val)
            ),
        )
    };
    let (status, resp) = http_request_json_with_status("DELETE", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im reaction delete")?;
    if !print_formatted_json(&resp, &format)? {
        println!(
            "{} Deleted reaction '{}' from '{}'.",
            "✓".bright_green(),
            resp["reaction_id"].as_str().unwrap_or("-"),
            message_id
        );
    }
    Ok(())
}

// ─── Read ────────────────────────────────────────────────────────────────────

pub(super) fn handle_im_read(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut expand_forward = true;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--provider" => {
                provider = Some(require_flag_value(args, i, "--provider")?.to_string());
                i += 2;
            }
            "--expand-forward" => {
                expand_forward = true;
                i += 1;
            }
            "--no-expand-forward" => {
                expand_forward = false;
                i += 1;
            }
            "--format" => {
                format = require_flag_value(args, i, "--format")?.to_string();
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im read option '{other}'"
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
            "message_id is required: bifrost im read <MESSAGE_ID> [--expand-forward] [--provider <ID>] [--format human|json|json-pretty]"
                .to_string(),
        )
    })?;
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let url = api_url(
        host,
        port,
        &format!(
            "/messages/{}?provider_id={}&expand_forward={}",
            urlencoding::encode(&message_id),
            urlencoding::encode(&provider_id),
            expand_forward
        ),
    );
    let (status, resp) = http_request_json_with_status("GET", &url, None)?;
    ensure_http_ok(status, &resp, &format, "im read")?;
    if !print_formatted_json(&resp, &format)? {
        let msg = &resp["message"];
        println!(
            "{} {}",
            "Message:".bold(),
            msg["message_id"].as_str().unwrap_or(&message_id)
        );
        println!("  Chat:     {}", msg["chat_id"].as_str().unwrap_or("-"));
        println!(
            "  Sender:   {} ({})",
            msg["sender_id"].as_str().unwrap_or("-"),
            msg["sender_type"].as_str().unwrap_or("unknown")
        );
        println!("  Type:     {}", msg["msg_type"].as_str().unwrap_or("-"));
        if let Some(ts) = msg["create_time"].as_i64() {
            println!("  Time:     {}", format_timestamp(ts));
        }
        println!("  Text:\n{}", msg["text"].as_str().unwrap_or(""));
    }
    Ok(())
}

// ─── Media Download ──────────────────────────────────────────────────────────

pub(super) fn handle_im_media(host: &str, port: u16, args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("download") => handle_im_media_download(host, port, &args[1..]),
        _ => Err(BifrostError::Config(
            "Usage: bifrost im media download <MESSAGE_ID> --file-key <KEY> --type <image|file> --out <LOCAL_PATH> [--provider <ID>] [--format human|json|json-pretty]"
                .to_string(),
        )),
    }
}

fn handle_im_media_download(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut message_id: Option<String> = None;
    let mut file_key: Option<String> = None;
    let mut resource_type: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--file-key" => {
                file_key = Some(require_flag_value(args, i, "--file-key")?.to_string());
                i += 2;
            }
            "--type" => {
                resource_type = Some(require_flag_value(args, i, "--type")?.to_string());
                i += 2;
            }
            "--out" => {
                out_path = Some(require_flag_value(args, i, "--out")?.to_string());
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
                    "unknown im media download option '{other}'"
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
        BifrostError::Config("message_id is required for im media download".to_string())
    })?;
    let file_key =
        file_key.ok_or_else(|| BifrostError::Config("--file-key <KEY> is required".to_string()))?;
    let resource_type = resource_type
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| BifrostError::Config("--type <image|file> is required".to_string()))?;
    if !matches!(resource_type.as_str(), "image" | "file") {
        return Err(BifrostError::Config(format!(
            "--type must be 'image' or 'file', got '{resource_type}'"
        )));
    }
    let out_path = out_path.ok_or_else(|| {
        BifrostError::Config(
            "--out <LOCAL_PATH> is required (binary content is never written to stdout)"
                .to_string(),
        )
    })?;
    if out_path.trim() == "-" {
        return Err(BifrostError::Config(
            "--out '-' is not allowed; specify a local file path".to_string(),
        ));
    }

    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;
    let url = api_url(
        host,
        port,
        &format!(
            "/messages/{}/resources/{}?provider_id={}&type={}",
            urlencoding::encode(&message_id),
            urlencoding::encode(&file_key),
            urlencoding::encode(&provider_id),
            urlencoding::encode(&resource_type)
        ),
    );
    let agent = bifrost_core::direct_ureq_agent();
    let result = crate::commands::client::authenticated_request(&agent, "GET", &url).call();
    let response = match result {
        Ok(resp) => resp,
        Err(bifrost_core::admin_http::Error::Status(status, resp)) => {
            let err_json = read_im_json_response(resp).unwrap_or_else(|_| json!({}));
            return ensure_http_ok(status, &err_json, &format, "im media download");
        }
        Err(error) => {
            return Err(BifrostError::Network(format!(
                "im media download HTTP GET failed: {error}"
            )));
        }
    };
    let content_type = response
        .header("Content-Type")
        .unwrap_or("application/octet-stream")
        .to_string();
    let mut bytes = Vec::new();
    response
        .into_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| BifrostError::Network(format!("failed to read media response body: {e}")))?;

    let target_path = Path::new(&out_path);
    if let Some(parent) = target_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| {
            BifrostError::Io(std::io::Error::other(format!(
                "failed to create output directory '{}': {e}",
                parent.display()
            )))
        })?;
    }
    fs::write(target_path, &bytes).map_err(|e| {
        BifrostError::Io(std::io::Error::other(format!(
            "failed to write downloaded media to '{}': {e}",
            target_path.display()
        )))
    })?;

    let receipt = json!({
        "status": "success",
        "provider_id": provider_id,
        "message_id": message_id,
        "file_key": file_key,
        "type": resource_type,
        "output_path": out_path,
        "bytes": bytes.len(),
        "content_type": content_type,
    });
    if !print_formatted_json(&receipt, &format)? {
        println!(
            "{} Downloaded {} ({} bytes, {}) -> {}",
            "✓".bright_green(),
            file_key,
            bytes.len(),
            content_type,
            out_path
        );
    }
    Ok(())
}

// ─── Forward ─────────────────────────────────────────────────────────────────

pub(super) fn handle_im_forward(host: &str, port: u16, args: &[String]) -> Result<()> {
    let mut provider: Option<String> = None;
    let mut format = "human".to_string();
    let mut merge_mode = false;
    let mut thread_id: Option<String> = None;
    let mut message_ids: Vec<String> = Vec::new();

    let mut owner_dest = false;
    let mut target_alias: Option<String> = None;
    let mut chat_id: Option<String> = None;
    let mut receive_id_type: Option<String> = None;
    let mut receive_id: Option<String> = None;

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
            "--merge" => {
                merge_mode = true;
                i += 1;
            }
            "--thread" => {
                thread_id = Some(require_flag_value(args, i, "--thread")?.to_string());
                i += 2;
            }
            "--owner" => {
                owner_dest = true;
                i += 1;
            }
            "--target" => {
                target_alias = Some(require_flag_value(args, i, "--target")?.to_string());
                i += 2;
            }
            "--chat-id" => {
                chat_id = Some(require_flag_value(args, i, "--chat-id")?.to_string());
                i += 2;
            }
            "--receive-id-type" => {
                receive_id_type =
                    Some(require_flag_value(args, i, "--receive-id-type")?.to_string());
                i += 2;
            }
            "--receive-id" => {
                receive_id = Some(require_flag_value(args, i, "--receive-id")?.to_string());
                i += 2;
            }
            other if other.starts_with('-') => {
                return Err(BifrostError::Config(format!(
                    "unknown im forward option '{other}'"
                )));
            }
            positional => {
                message_ids.push(positional.to_string());
                i += 1;
            }
        }
    }
    validate_output_format(&format)?;

    let destination = build_forward_destination(
        owner_dest,
        target_alias,
        chat_id,
        receive_id_type,
        receive_id,
    )?;

    if merge_mode && thread_id.is_some() {
        return Err(BifrostError::Config(
            "--merge and --thread are mutually exclusive".to_string(),
        ));
    }
    let provider_id = resolve_feishu_provider_id(host, port, provider.as_deref())?;

    let (url, payload) = if let Some(tid) = thread_id {
        if !message_ids.is_empty() {
            return Err(BifrostError::Config(
                "positional message_id cannot be combined with --thread".to_string(),
            ));
        }
        (
            api_url(
                host,
                port,
                &format!("/threads/{}/forward", urlencoding::encode(&tid)),
            ),
            json!({
                "provider_id": provider_id,
                "destination": destination,
            }),
        )
    } else if merge_mode {
        if message_ids.is_empty() {
            return Err(BifrostError::Config(
                "--merge requires one or more <MESSAGE_ID> positional arguments".to_string(),
            ));
        }
        (
            api_url(host, port, "/messages/merge-forward"),
            json!({
                "provider_id": provider_id,
                "message_ids": message_ids,
                "destination": destination,
            }),
        )
    } else {
        if message_ids.len() != 1 {
            return Err(BifrostError::Config(
                "single forward requires exactly one <MESSAGE_ID> (or use --merge / --thread)"
                    .to_string(),
            ));
        }
        (
            api_url(host, port, "/messages/forward"),
            json!({
                "provider_id": provider_id,
                "message_id": message_ids[0],
                "destination": destination,
            }),
        )
    };

    let (status, resp) = http_request_json_with_status("POST", &url, Some(&payload))?;
    ensure_http_ok(status, &resp, &format, "im forward")?;
    if !print_formatted_json(&resp, &format)? {
        println!(
            "{} Forwarded ({}) -> {} (message_id={}).",
            "✓".bright_green(),
            resp["mode"].as_str().unwrap_or("single"),
            resp["destination"].as_str().unwrap_or("-"),
            resp["message_id"].as_str().unwrap_or("-")
        );
    }
    Ok(())
}

fn build_forward_destination(
    owner: bool,
    target: Option<String>,
    chat_id: Option<String>,
    receive_id_type: Option<String>,
    receive_id: Option<String>,
) -> Result<Value> {
    let direct_pair = match (receive_id_type, receive_id) {
        (Some(t), Some(id)) => Some((t, id)),
        (Some(_), None) | (None, Some(_)) => {
            return Err(BifrostError::Config(
                "--receive-id-type and --receive-id must be specified together".to_string(),
            ));
        }
        (None, None) => None,
    };
    let count = usize::from(owner)
        + usize::from(target.is_some())
        + usize::from(chat_id.is_some())
        + usize::from(direct_pair.is_some());
    if count != 1 {
        return Err(BifrostError::Config(
            "specify exactly one destination: --owner, --target <ALIAS>, --chat-id <CHAT_ID>, or --receive-id-type <TYPE> --receive-id <ID>"
                .to_string(),
        ));
    }
    if owner {
        Ok(json!({ "mode": "owner" }))
    } else if let Some(target_id) = target {
        Ok(json!({ "mode": "target", "target_id": target_id }))
    } else if let Some(cid) = chat_id {
        Ok(json!({ "mode": "direct", "receive_id_type": "chat_id", "receive_id": cid }))
    } else {
        let (rtype, rid) = direct_pair.unwrap();
        Ok(json!({ "mode": "direct", "receive_id_type": rtype, "receive_id": rid }))
    }
}
