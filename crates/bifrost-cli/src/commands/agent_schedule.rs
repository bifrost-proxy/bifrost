use std::time::{SystemTime, UNIX_EPOCH};

use colored::Colorize;
use serde_json::{json, Value};

use bifrost_core::{BifrostError, Result};

use crate::cli::{AgentScheduleCommands, AgentScheduleUpdateArgs, AgentScheduleUpsertArgs};

fn schedule_url(host: &str, port: u16, path: &str) -> String {
    super::client::api_url_with_host(host, port, &format!("/im-gateway/manager/schedules{path}"))
}

fn parse_ureq_response(
    result: std::result::Result<
        bifrost_core::admin_http::Response,
        bifrost_core::admin_http::Error,
    >,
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
                .unwrap_or(body);
            Err(BifrostError::Config(format!(
                "{context} failed (HTTP {code}): {detail}"
            )))
        }
        Err(e) => Err(BifrostError::Network(format!("{context}: {e}"))),
    }
}

fn with_caller_session(
    req: bifrost_core::admin_http::Request,
    caller_session: Option<&str>,
) -> bifrost_core::admin_http::Request {
    let session = caller_session
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            std::env::var("BIFROST_SESSION_KEY")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        });
    if let Some(session) = session {
        req.set("X-Bifrost-Session-Key", &session)
    } else {
        req
    }
}

fn http_get_json(url: &str, context: &str) -> Result<Value> {
    let agent = bifrost_core::direct_ureq_agent();
    let res = super::client::authenticated_request(&agent, "GET", url).call();
    parse_ureq_response(res, context)
}

fn http_post_json(
    url: &str,
    body: &Value,
    caller_session: Option<&str>,
    context: &str,
) -> Result<Value> {
    let agent = bifrost_core::direct_ureq_agent();
    let req = with_caller_session(
        super::client::authenticated_request(&agent, "POST", url),
        caller_session,
    );
    parse_ureq_response(req.send_json(body), context)
}

fn http_patch_json(
    url: &str,
    body: &Value,
    caller_session: Option<&str>,
    context: &str,
) -> Result<Value> {
    let agent = bifrost_core::direct_ureq_agent();
    let req = with_caller_session(
        super::client::authenticated_request(&agent, "PATCH", url),
        caller_session,
    );
    parse_ureq_response(req.send_json(body), context)
}

fn http_delete_json(url: &str, caller_session: Option<&str>, context: &str) -> Result<Value> {
    let agent = bifrost_core::direct_ureq_agent();
    let req = with_caller_session(
        super::client::authenticated_request(&agent, "DELETE", url),
        caller_session,
    );
    parse_ureq_response(req.call(), context)
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
    );
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Parse either raw integer milliseconds (`"60000"`) or human-readable duration (`"15m"`, `"2h"`, `"1h30m"`, `"1d"`).
pub(crate) fn parse_duration_ms(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BifrostError::Config("duration cannot be empty".to_string()));
    }
    if let Ok(ms) = trimmed.parse::<u64>() {
        if ms == 0 {
            return Err(BifrostError::Config(
                "duration must be greater than 0".to_string(),
            ));
        }
        return Ok(ms);
    }
    let mut total_ms: u64 = 0;
    let mut num_buf = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_digit() {
            num_buf.push(ch);
            continue;
        }
        if ch.is_whitespace() {
            continue;
        }
        if num_buf.is_empty() {
            return Err(BifrostError::Config(format!(
                "invalid duration '{raw}': expected digits before unit '{ch}'"
            )));
        }
        let amount = num_buf
            .parse::<u64>()
            .map_err(|_| BifrostError::Config(format!("invalid duration number in '{raw}'")))?;
        num_buf.clear();
        let mut unit = String::from(ch.to_ascii_lowercase());
        while let Some(&next) = chars.peek() {
            if next.is_ascii_alphabetic() {
                unit.push(next.to_ascii_lowercase());
                chars.next();
            } else {
                break;
            }
        }
        let multiplier: u64 = match unit.as_str() {
            "ms" => 1,
            "s" | "sec" | "secs" => 1_000,
            "m" | "min" | "mins" => 60_000,
            "h" | "hr" | "hrs" => 3_600_000,
            "d" | "day" | "days" => 86_400_000,
            _ => {
                return Err(BifrostError::Config(format!(
                    "unsupported duration unit '{unit}' in '{raw}' (use ms, s, m, h, d)"
                )));
            }
        };
        let delta = amount
            .checked_mul(multiplier)
            .ok_or_else(|| BifrostError::Config(format!("duration overflow in '{raw}'")))?;
        total_ms = total_ms
            .checked_add(delta)
            .ok_or_else(|| BifrostError::Config(format!("duration overflow in '{raw}'")))?;
    }
    if !num_buf.is_empty() {
        return Err(BifrostError::Config(format!(
            "trailing number without unit in duration '{raw}'"
        )));
    }
    if total_ms == 0 {
        return Err(BifrostError::Config(
            "duration must be greater than 0".to_string(),
        ));
    }
    Ok(total_ms)
}

/// Parse an absolute timestamp given as Unix epoch millis or RFC3339 (`2026-12-25T17:00:00+08:00`).
pub(crate) fn parse_run_at_ms(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BifrostError::Config(
            "timestamp cannot be empty".to_string(),
        ));
    }
    if let Ok(ms) = trimmed.parse::<u64>() {
        if ms == 0 {
            return Err(BifrostError::Config(
                "timestamp must be greater than 0".to_string(),
            ));
        }
        return Ok(ms);
    }
    let dt = chrono::DateTime::parse_from_rfc3339(trimmed).map_err(|error| {
        BifrostError::Config(format!(
            "invalid timestamp '{raw}': expected Unix ms or RFC3339 ({error})"
        ))
    })?;
    u64::try_from(dt.timestamp_millis())
        .map_err(|_| BifrostError::Config(format!("timestamp '{raw}' is before Unix epoch")))
}

pub(crate) fn build_trigger_json(
    cron: Option<&str>,
    timezone: Option<&str>,
    every: Option<&str>,
    at: Option<&str>,
    delay_in: Option<&str>,
    base_now_ms: u64,
) -> Result<Option<Value>> {
    let specified = [
        cron.is_some(),
        every.is_some(),
        at.is_some(),
        delay_in.is_some(),
    ]
    .into_iter()
    .filter(|flag| *flag)
    .count();
    if specified > 1 {
        return Err(BifrostError::Config(
            "specify only one of --cron, --every, --at, or --in".to_string(),
        ));
    }
    if let Some(expr) = cron {
        let tz = timezone
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("UTC");
        return Ok(Some(json!({
            "type": "cron",
            "expr": expr.trim(),
            "timezone": tz,
        })));
    }
    if let Some(every_raw) = every {
        let every_ms = parse_duration_ms(every_raw)?;
        return Ok(Some(json!({
            "type": "interval",
            "every_ms": every_ms,
        })));
    }
    if let Some(at_raw) = at {
        let run_at = parse_run_at_ms(at_raw)?;
        return Ok(Some(json!({
            "type": "once",
            "run_at": run_at,
        })));
    }
    if let Some(in_raw) = delay_in {
        let offset = parse_duration_ms(in_raw)?;
        let run_at = base_now_ms
            .checked_add(offset)
            .ok_or_else(|| BifrostError::Config("delay timestamp overflow".to_string()))?;
        return Ok(Some(json!({
            "type": "once",
            "run_at": run_at,
        })));
    }
    Ok(None)
}

fn resolve_check_script_file_path(path: &std::path::Path) -> String {
    let raw = path.display().to_string();
    let trimmed = raw.trim();
    if trimmed.is_empty() || path.is_absolute() || trimmed.starts_with('~') {
        return trimmed.to_string();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path).display().to_string())
        .unwrap_or_else(|_| trimmed.to_string())
}

pub(crate) fn build_upsert_payload(
    args: &AgentScheduleUpsertArgs,
    base_now_ms: u64,
) -> Result<Value> {
    let prompt = match (&args.prompt, &args.prompt_file) {
        (Some(p), _) => p.clone(),
        (None, Some(path)) => std::fs::read_to_string(path).map_err(|e| {
            BifrostError::Config(format!("read prompt file '{}': {e}", path.display()))
        })?,
        (None, None) => {
            return Err(BifrostError::Config(
                "--prompt or --prompt-file is required".to_string(),
            ));
        }
    };
    let trigger = build_trigger_json(
        args.cron.as_deref(),
        args.timezone.as_deref(),
        args.every.as_deref(),
        args.at.as_deref(),
        args.delay_in.as_deref(),
        base_now_ms,
    )?
    .ok_or_else(|| {
        BifrostError::Config(
            "a trigger is required: pass one of --cron, --every, --at, or --in".to_string(),
        )
    })?;

    if args.check_cmd.is_some() && args.check_script_file.is_some() {
        return Err(BifrostError::Config(
            "specify only one of --check-cmd or --check-script-file".to_string(),
        ));
    }
    if args.check_timeout_secs.is_some()
        && args.check_cmd.is_none()
        && args.check_script_file.is_none()
    {
        return Err(BifrostError::Config(
            "--check-timeout-secs requires --check-cmd or --check-script-file".to_string(),
        ));
    }

    let mut body = json!({
        "name": args.name,
        "enabled": !args.disabled,
        "trigger": trigger,
        "prompt": prompt,
    });
    if let Some(v) = &args.provider {
        body["providerId"] = json!(v);
    }
    if let Some(v) = &args.target {
        body["targetId"] = json!(v);
    }
    if let Some(v) = &args.target_mode {
        body["targetMode"] = json!(v);
    }
    if let Some(v) = &args.parent_session {
        body["parentSessionKey"] = json!(v);
    }
    if let Some(v) = &args.session_mode {
        body["sessionMode"] = json!(v);
    }
    if args.keep_isolated_session {
        body["resetSessionEachRun"] = json!(false);
    }
    if let Some(v) = &args.delivery {
        body["deliveryMode"] = json!(v);
    }
    if let Some(v) = &args.misfire {
        body["misfirePolicy"] = json!(v);
    }
    if let Some(v) = &args.misfire_grace {
        body["misfireGraceMs"] = json!(parse_duration_ms(v)?);
    }
    if let Some(v) = &args.concurrency {
        body["concurrencyPolicy"] = json!(v);
    }
    if let Some(v) = &args.runner {
        body["runnerId"] = json!(v);
    }
    if let Some(v) = &args.model {
        body["model"] = json!(v);
    }
    if let Some(v) = &args.effort {
        body["reasoningEffort"] = json!(v);
    }
    if let Some(cwd) = &args.cwd {
        body["workDir"] = json!(cwd.display().to_string());
    }
    if let Some(cmd) = &args.check_cmd {
        if cmd.trim().is_empty() {
            return Err(BifrostError::Config(
                "--check-cmd cannot be empty".to_string(),
            ));
        }
        body["checkCmd"] = json!(cmd);
    }
    if let Some(path) = &args.check_script_file {
        let resolved = resolve_check_script_file_path(path);
        if resolved.is_empty() {
            return Err(BifrostError::Config(
                "--check-script-file cannot be empty".to_string(),
            ));
        }
        body["checkScriptFile"] = json!(resolved);
    }
    if let Some(secs) = args.check_timeout_secs {
        if secs == 0 {
            return Err(BifrostError::Config(
                "--check-timeout-secs must be greater than 0".to_string(),
            ));
        }
        body["checkTimeoutSecs"] = json!(secs);
    }
    if let Some(secs) = args.timeout_secs {
        body["timeoutMs"] = json!(secs.saturating_mul(1_000));
    }
    if let Some(v) = args.max_runs {
        body["maxRuns"] = json!(v);
    }
    if let Some(exp) = &args.expires_at {
        body["expiresAt"] = json!(parse_run_at_ms(exp)?);
    }
    if let Some(v) = args.max_failures {
        body["maxConsecutiveFailures"] = json!(v);
    }
    if args.retry_max.is_some() || args.retry_delay_ms.is_some() {
        body["retry"] = json!({
            "max_retries": args.retry_max.unwrap_or(0),
            "delay_ms": args.retry_delay_ms.unwrap_or(0),
        });
    }
    if let Some(v) = &args.idempotency_key {
        body["idempotencyKey"] = json!(v);
    }
    Ok(body)
}

pub(crate) fn build_update_patch(
    args: &AgentScheduleUpdateArgs,
    base_now_ms: u64,
) -> Result<Value> {
    if args.clear_check
        && (args.check_cmd.is_some()
            || args.check_script_file.is_some()
            || args.check_timeout_secs.is_some())
    {
        return Err(BifrostError::Config(
            "cannot combine --clear-check with --check-cmd, --check-script-file, or --check-timeout-secs"
                .to_string(),
        ));
    }
    if args.check_cmd.is_some() && args.check_script_file.is_some() {
        return Err(BifrostError::Config(
            "specify only one of --check-cmd or --check-script-file".to_string(),
        ));
    }

    let mut patch = json!({});
    if let Some(v) = &args.name {
        patch["name"] = json!(v);
    }
    if let Some(v) = &args.prompt {
        patch["prompt"] = json!(v);
    }
    if let Some(trigger) = build_trigger_json(
        args.cron.as_deref(),
        args.timezone.as_deref(),
        args.every.as_deref(),
        args.at.as_deref(),
        args.delay_in.as_deref(),
        base_now_ms,
    )? {
        patch["trigger"] = trigger;
    }
    if let Some(v) = &args.session_mode {
        patch["sessionMode"] = json!(v);
    }
    if let Some(v) = &args.delivery {
        patch["deliveryMode"] = json!(v);
    }
    if let Some(v) = &args.misfire {
        patch["misfirePolicy"] = json!(v);
    }
    if let Some(v) = &args.runner {
        patch["runnerId"] = json!(v);
    }
    if let Some(v) = &args.model {
        patch["model"] = json!(v);
    }
    if let Some(v) = &args.effort {
        patch["reasoningEffort"] = json!(v);
    }
    if args.clear_check {
        patch["clearCheck"] = json!(true);
    }
    if let Some(cmd) = &args.check_cmd {
        if cmd.trim().is_empty() {
            patch["clearCheck"] = json!(true);
        } else {
            patch["checkCmd"] = json!(cmd);
        }
    }
    if let Some(path) = &args.check_script_file {
        let resolved = resolve_check_script_file_path(path);
        if resolved.is_empty() {
            patch["clearCheck"] = json!(true);
        } else {
            patch["checkScriptFile"] = json!(resolved);
        }
    }
    if let Some(secs) = args.check_timeout_secs {
        if secs == 0 {
            return Err(BifrostError::Config(
                "--check-timeout-secs must be greater than 0".to_string(),
            ));
        }
        patch["checkTimeoutSecs"] = json!(secs);
    }
    if let Some(secs) = args.timeout_secs {
        patch["timeout_ms"] = json!(secs.saturating_mul(1_000));
    }
    if let Some(v) = args.max_runs {
        patch["maxRuns"] = json!(v);
    }
    if let Some(v) = args.max_failures {
        patch["maxConsecutiveFailures"] = json!(v);
    }
    Ok(patch)
}

pub fn handle_agent_schedule_command(
    host: &str,
    port: u16,
    action: AgentScheduleCommands,
) -> Result<()> {
    match action {
        AgentScheduleCommands::List {
            provider,
            all,
            enabled,
            json: raw_json,
        } => {
            let mut params = Vec::new();
            if let Some(p) = provider.as_deref() {
                params.push(format!("provider_id={}", urlencoding::encode(p)));
            }
            if all {
                params.push("task_type=all".to_string());
            }
            if let Some(flag) = enabled {
                params.push(format!("enabled={flag}"));
            }
            let suffix = if params.is_empty() {
                String::new()
            } else {
                format!("?{}", params.join("&"))
            };
            let resp = http_get_json(&schedule_url(host, port, &suffix), "list manager schedules")?;
            if raw_json {
                print_json(&resp);
                return Ok(());
            }
            let items = resp
                .get("schedules")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if items.is_empty() {
                println!("No Manager schedules configured.");
                return Ok(());
            }
            for item in items {
                let id = item["id"].as_str().unwrap_or("-");
                let name = item["name"].as_str().unwrap_or("-");
                let active = item["enabled"].as_bool().unwrap_or(false);
                let state = if active {
                    "enabled".bright_green().to_string()
                } else if item["auto_paused_reason"].is_string() {
                    "auto_paused".bright_red().to_string()
                } else {
                    "paused".yellow().to_string()
                };
                let runs = item["run_count"].as_u64().unwrap_or(0);
                println!("  {} [{}] \"{}\" runs={}", id.cyan(), state, name, runs);
            }
            Ok(())
        }
        AgentScheduleCommands::Preview(args) => {
            let body = build_upsert_payload(&args, now_ms())?;
            let resp = http_post_json(
                &schedule_url(host, port, "/preview"),
                &body,
                args.parent_session.as_deref(),
                "preview manager schedule",
            )?;
            if args.json {
                print_json(&resp);
            } else {
                println!(
                    "{} Preview ready for '{}'",
                    "✓".bright_green(),
                    resp["schedule"]["name"].as_str().unwrap_or("-")
                );
                if let Some(pf) = resp["schedule"]["manager"]["preflight"].as_object() {
                    if let Some(cmd) = pf
                        .get("script_text")
                        .or_else(|| pf.get("script_file"))
                        .and_then(Value::as_str)
                    {
                        println!("  Preflight: {cmd}");
                    }
                }
                if let Some(times) = resp["upcoming_run_times"].as_array() {
                    println!("  Upcoming runs ({}): {:?}", times.len(), times);
                }
            }
            Ok(())
        }
        AgentScheduleCommands::Add(args) => {
            let body = build_upsert_payload(&args, now_ms())?;
            let resp = http_post_json(
                &schedule_url(host, port, ""),
                &body,
                args.parent_session.as_deref(),
                "create manager schedule",
            )?;
            if args.json {
                print_json(&resp);
            } else {
                let id = resp["schedule"]["id"].as_str().unwrap_or("-");
                let title = resp["schedule"]["name"].as_str().unwrap_or("-");
                println!(
                    "{} Manager schedule '{}' ({}) created.",
                    "✓".bright_green(),
                    title,
                    id.cyan()
                );
            }
            Ok(())
        }
        AgentScheduleCommands::Get { id, json: raw_json } => {
            let resp = http_get_json(
                &schedule_url(host, port, &format!("/{}", urlencoding::encode(&id))),
                "get manager schedule",
            )?;
            if raw_json {
                print_json(&resp);
            } else {
                let sched = &resp["schedule"];
                println!(
                    "{} \"{}\" enabled={} runs={} failures={}",
                    sched["id"].as_str().unwrap_or(&id).cyan(),
                    sched["name"].as_str().unwrap_or("-"),
                    sched["enabled"].as_bool().unwrap_or(false),
                    sched["run_count"].as_u64().unwrap_or(0),
                    sched["consecutive_failures"].as_u64().unwrap_or(0),
                );
            }
            Ok(())
        }
        AgentScheduleCommands::Update(args) => {
            let patch = build_update_patch(&args, now_ms())?;
            let resp = http_patch_json(
                &schedule_url(host, port, &format!("/{}", urlencoding::encode(&args.id))),
                &patch,
                None,
                "update manager schedule",
            )?;
            if args.json {
                print_json(&resp);
            } else {
                println!(
                    "{} Schedule '{}' updated.",
                    "✓".bright_green(),
                    args.id.cyan()
                );
            }
            Ok(())
        }
        AgentScheduleCommands::Pause { id, json: raw_json } => {
            let resp = http_post_json(
                &schedule_url(host, port, &format!("/{}/pause", urlencoding::encode(&id))),
                &json!({}),
                None,
                "pause manager schedule",
            )?;
            if raw_json {
                print_json(&resp);
            } else {
                println!("{} Schedule '{}' paused.", "✓".bright_green(), id.cyan());
            }
            Ok(())
        }
        AgentScheduleCommands::Resume { id, json: raw_json } => {
            let resp = http_post_json(
                &schedule_url(host, port, &format!("/{}/resume", urlencoding::encode(&id))),
                &json!({}),
                None,
                "resume manager schedule",
            )?;
            if raw_json {
                print_json(&resp);
            } else {
                println!("{} Schedule '{}' resumed.", "✓".bright_green(), id.cyan());
            }
            Ok(())
        }
        AgentScheduleCommands::Run { id, json: raw_json } => {
            let resp = http_post_json(
                &schedule_url(host, port, &format!("/{}/run", urlencoding::encode(&id))),
                &json!({}),
                None,
                "run manager schedule",
            )?;
            if raw_json {
                print_json(&resp);
            } else {
                let run_id = resp["run"]["run_id"].as_str().unwrap_or("-");
                let status = resp["run"]["status"].as_str().unwrap_or("-");
                println!(
                    "{} Schedule '{}' executed (run_id={}, status={}).",
                    "✓".bright_green(),
                    id.cyan(),
                    run_id.dimmed(),
                    status
                );
            }
            Ok(())
        }
        AgentScheduleCommands::Logs {
            id,
            limit,
            json: raw_json,
        } => {
            let resp = http_get_json(
                &schedule_url(host, port, &format!("/{}/runs", urlencoding::encode(&id))),
                "get manager schedule runs",
            )?;
            let mut runs = resp
                .get("runs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if runs.len() > limit {
                let start = runs.len() - limit;
                runs = runs.split_off(start);
            }
            if raw_json {
                print_json(&json!({ "scheduleId": id, "runs": runs }));
                return Ok(());
            }
            if runs.is_empty() {
                println!("No runs recorded for schedule '{id}'.");
                return Ok(());
            }
            for run in runs {
                println!(
                    "  {} status={} delivery={} duration={}ms",
                    run["run_id"].as_str().unwrap_or("-").dimmed(),
                    run["status"].as_str().unwrap_or("-"),
                    run["delivery_status"].as_str().unwrap_or("-"),
                    run["duration_ms"].as_u64().unwrap_or(0)
                );
            }
            Ok(())
        }
        AgentScheduleCommands::Delete { id, json: raw_json } => {
            let resp = http_delete_json(
                &schedule_url(host, port, &format!("/{}", urlencoding::encode(&id))),
                None,
                "delete manager schedule",
            )?;
            if raw_json {
                print_json(&resp);
            } else {
                println!("{} Schedule '{}' deleted.", "✓".bright_green(), id.cyan());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_duration_ms_supports_human_units_and_rejects_invalid_inputs() {
        assert_eq!(parse_duration_ms("60000").unwrap(), 60_000);
        assert_eq!(parse_duration_ms("30s").unwrap(), 30_000);
        assert_eq!(parse_duration_ms("15m").unwrap(), 900_000);
        assert_eq!(parse_duration_ms("2h").unwrap(), 7_200_000);
        assert_eq!(parse_duration_ms("1h30m").unwrap(), 5_400_000);
        assert_eq!(parse_duration_ms("1d").unwrap(), 86_400_000);
        assert!(parse_duration_ms("").is_err());
        assert!(parse_duration_ms("0").is_err());
        assert!(parse_duration_ms("5w").is_err());
        assert!(parse_duration_ms("m5").is_err());
        assert!(parse_duration_ms("1h30").is_err());
    }

    #[test]
    fn parse_run_at_ms_accepts_unix_ms_and_rfc3339() {
        assert_eq!(parse_run_at_ms("1800000000000").unwrap(), 1_800_000_000_000);
        let parsed = parse_run_at_ms("2026-12-25T17:00:00+08:00").unwrap();
        let expected = chrono::DateTime::parse_from_rfc3339("2026-12-25T09:00:00Z")
            .unwrap()
            .timestamp_millis() as u64;
        assert_eq!(parsed, expected);
        assert!(parse_run_at_ms("").is_err());
        assert!(parse_run_at_ms("0").is_err());
        assert!(parse_run_at_ms("not-a-timestamp").is_err());
    }

    #[test]
    fn build_upsert_payload_supports_once_cron_interval_and_rejects_ambiguous_triggers() {
        let base_now = 1_750_000_000_000u64;
        let flags = AgentScheduleUpsertArgs {
            name: "CI Check".to_string(),
            prompt: Some("Check PR CI".to_string()),
            prompt_file: None,
            cron: None,
            timezone: None,
            every: None,
            at: None,
            delay_in: Some("15m".to_string()),
            provider: Some("feishu-main".to_string()),
            target: Some("oc_chat".to_string()),
            target_mode: Some("source_thread".to_string()),
            parent_session: Some("feishu-main:ou_owner".to_string()),
            session_mode: Some("isolated_manager".to_string()),
            keep_isolated_session: true,
            delivery: Some("auto".to_string()),
            misfire: Some("coalesce_one".to_string()),
            misfire_grace: Some("30m".to_string()),
            concurrency: Some("skip_if_running".to_string()),
            runner: Some("codex".to_string()),
            model: Some("gpt-5".to_string()),
            effort: Some("low".to_string()),
            cwd: Some(std::path::PathBuf::from("/tmp/repo")),
            check_cmd: Some("python3 check.py --gate".to_string()),
            check_script_file: None,
            check_timeout_secs: Some(45),
            timeout_secs: Some(120),
            max_runs: Some(3),
            expires_at: Some("1900000000000".to_string()),
            max_failures: Some(4),
            retry_max: Some(1),
            retry_delay_ms: Some(5000),
            idempotency_key: Some("idem-1".to_string()),
            disabled: false,
            json: true,
        };
        let payload = build_upsert_payload(&flags, base_now).unwrap();
        assert_eq!(payload["trigger"]["type"], "once");
        assert_eq!(payload["trigger"]["run_at"], base_now + 900_000);
        assert_eq!(payload["sessionMode"], "isolated_manager");
        assert_eq!(payload["resetSessionEachRun"], false);
        assert_eq!(payload["deliveryMode"], "auto");
        assert_eq!(payload["misfirePolicy"], "coalesce_one");
        assert_eq!(payload["misfireGraceMs"], 1_800_000);
        assert_eq!(payload["checkCmd"], "python3 check.py --gate");
        assert_eq!(payload["checkTimeoutSecs"], 45);
        assert_eq!(payload["timeoutMs"], 120_000);
        assert_eq!(payload["maxRuns"], 3);
        assert_eq!(payload["maxConsecutiveFailures"], 4);

        let conflicting = build_trigger_json(
            Some("0 9 * * *"),
            Some("Asia/Shanghai"),
            Some("5m"),
            None,
            None,
            base_now,
        );
        assert!(conflicting.is_err());

        assert!(build_trigger_json(
            Some("0 9 * * *"),
            Some("Asia/Shanghai"),
            None,
            None,
            None,
            base_now
        )
        .unwrap()
        .is_some());
        assert!(
            build_trigger_json(None, None, Some("5m"), None, None, base_now)
                .unwrap()
                .is_some()
        );
        assert!(
            build_trigger_json(None, None, None, Some("1800000000000"), None, base_now)
                .unwrap()
                .is_some()
        );
        assert!(build_trigger_json(None, None, None, None, None, base_now)
            .unwrap()
            .is_none());
    }

    #[test]
    fn handle_agent_schedule_command_exercises_all_subcommands_against_mock_http_server() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let end = pos + 4;
                            header_end = Some(end);
                            let headers = String::from_utf8_lossy(&raw[..end]);
                            for line in headers.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&raw);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.contains("force-403") {
                    let body = r#"{"error":"worker forbidden"}"#;
                    let resp = format!(
                        "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    continue;
                }
                let body = if first_line.starts_with("GET ") && first_line.contains("/runs") {
                    json!({
                        "scheduleId": "s1",
                        "runs": [
                            {"run_id": "r1", "status": "success", "delivery_status": "delivered", "duration_ms": 12},
                            {"run_id": "r2", "status": "success", "delivery_status": "silent_no_action", "duration_ms": 8}
                        ]
                    })
                } else if first_line.starts_with("GET ") && first_line.contains("/s1") {
                    json!({
                        "schedule": {"id": "s1", "name": "Digest", "enabled": true, "run_count": 2, "consecutive_failures": 0},
                        "runs": []
                    })
                } else if first_line.starts_with("GET ") {
                    json!({
                        "schedules": [
                            {"id": "s1", "name": "Digest", "enabled": true, "run_count": 2},
                            {"id": "s2", "name": "Broken", "enabled": false, "auto_paused_reason": "circuit breaker", "run_count": 5},
                            {"id": "s3", "name": "Paused", "enabled": false, "run_count": 0}
                        ],
                        "summary": {"total": 3, "active": 1, "paused": 2, "autoPaused": 1, "maxPerProvider": 30}
                    })
                } else if first_line.contains("/preview") {
                    json!({
                        "schedule": {
                            "id": "s1",
                            "name": "Digest",
                            "enabled": true,
                            "manager": {
                                "prompt": "Run check",
                                "preflight": { "script_text": "echo NO_ACTION", "timeout_ms": 60000 }
                            }
                        },
                        "upcoming_run_times": [1800000000000u64, 1800000060000u64]
                    })
                } else if first_line.contains("/run") {
                    json!({
                        "success": true,
                        "run": {"run_id": "r9", "status": "success", "delivery_status": "delivered"}
                    })
                } else {
                    json!({
                        "success": true,
                        "schedule": {"id": "s1", "name": "Digest", "enabled": true}
                    })
                }
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                if first_line.starts_with("DELETE ") && first_line.contains("shutdown") {
                    break;
                }
            }
        });

        let base_upsert = |json_out: bool| AgentScheduleUpsertArgs {
            name: "Digest".to_string(),
            prompt: Some("Run check".to_string()),
            prompt_file: None,
            cron: Some("0 9 * * 1-5".to_string()),
            timezone: Some("Asia/Shanghai".to_string()),
            every: None,
            at: None,
            delay_in: None,
            provider: Some("feishu-main".to_string()),
            target: Some("owner".to_string()),
            target_mode: Some("owner".to_string()),
            parent_session: Some("feishu-main:ou_owner".to_string()),
            session_mode: Some("isolated_manager".to_string()),
            keep_isolated_session: false,
            delivery: Some("auto".to_string()),
            misfire: Some("skip".to_string()),
            misfire_grace: None,
            concurrency: None,
            runner: None,
            model: None,
            effort: None,
            cwd: None,
            check_cmd: None,
            check_script_file: None,
            check_timeout_secs: None,
            timeout_secs: None,
            max_runs: None,
            expires_at: None,
            max_failures: None,
            retry_max: None,
            retry_delay_ms: None,
            idempotency_key: None,
            disabled: false,
            json: json_out,
        };

        for json_out in [true, false] {
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::List {
                    provider: Some("feishu-main".to_string()),
                    all: true,
                    enabled: Some(true),
                    json: json_out,
                },
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Preview(Box::new(base_upsert(json_out))),
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Add(Box::new(base_upsert(json_out))),
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Get {
                    id: "s1".to_string(),
                    json: json_out,
                },
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Update(Box::new(AgentScheduleUpdateArgs {
                    id: "s1".to_string(),
                    name: Some("Updated".to_string()),
                    prompt: Some("New prompt".to_string()),
                    cron: None,
                    timezone: None,
                    every: Some("5m".to_string()),
                    at: None,
                    delay_in: None,
                    session_mode: Some("manager_session".to_string()),
                    delivery: Some("always".to_string()),
                    misfire: Some("coalesce_one".to_string()),
                    runner: Some("codex".to_string()),
                    model: Some("gpt-5".to_string()),
                    effort: Some("low".to_string()),
                    check_cmd: Some("echo NO_ACTION".to_string()),
                    check_script_file: None,
                    check_timeout_secs: Some(30),
                    clear_check: false,
                    timeout_secs: Some(60),
                    max_runs: Some(5),
                    max_failures: Some(3),
                    json: json_out,
                })),
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Pause {
                    id: "s1".to_string(),
                    json: json_out,
                },
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Resume {
                    id: "s1".to_string(),
                    json: json_out,
                },
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Run {
                    id: "s1".to_string(),
                    json: json_out,
                },
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Logs {
                    id: "s1".to_string(),
                    limit: 1,
                    json: json_out,
                },
            )
            .unwrap();
            handle_agent_schedule_command(
                "127.0.0.1",
                port,
                AgentScheduleCommands::Delete {
                    id: "s1".to_string(),
                    json: json_out,
                },
            )
            .unwrap();
        }

        // HTTP error handling
        let err = handle_agent_schedule_command(
            "127.0.0.1",
            port,
            AgentScheduleCommands::Delete {
                id: "force-403".to_string(),
                json: true,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("403"));

        // Shut down mock server cleanly
        let _ = handle_agent_schedule_command(
            "127.0.0.1",
            port,
            AgentScheduleCommands::Delete {
                id: "shutdown".to_string(),
                json: true,
            },
        );
        let _ = server.join();
    }

    #[test]
    fn build_upsert_and_update_preflight_flags_cover_valid_clear_and_error_cases() {
        let base_now = 1_750_000_000_000u64;
        let base_upsert = || AgentScheduleUpsertArgs {
            name: "MR Tracker".to_string(),
            prompt: Some("Process updates".to_string()),
            prompt_file: None,
            cron: None,
            timezone: None,
            every: Some("5m".to_string()),
            at: None,
            delay_in: None,
            provider: Some("feishu-main".to_string()),
            target: None,
            target_mode: None,
            parent_session: None,
            session_mode: None,
            keep_isolated_session: false,
            delivery: Some("auto".to_string()),
            misfire: None,
            misfire_grace: None,
            concurrency: None,
            runner: None,
            model: None,
            effort: None,
            cwd: None,
            check_cmd: None,
            check_script_file: None,
            check_timeout_secs: None,
            timeout_secs: None,
            max_runs: None,
            expires_at: None,
            max_failures: None,
            retry_max: None,
            retry_delay_ms: None,
            idempotency_key: None,
            disabled: false,
            json: true,
        };

        // Script file with relative path resolves to an absolute path.
        let mut with_file = base_upsert();
        with_file.check_script_file = Some(std::path::PathBuf::from("scripts/check.sh"));
        with_file.check_timeout_secs = Some(30);
        let payload = build_upsert_payload(&with_file, base_now).unwrap();
        let file_str = payload["checkScriptFile"].as_str().unwrap();
        assert!(file_str.ends_with("scripts/check.sh") || file_str.ends_with("scripts\\check.sh"));
        assert_eq!(payload["checkTimeoutSecs"], 30);

        // Home-relative ~ path is preserved as-is.
        let mut with_tilde = base_upsert();
        with_tilde.check_script_file = Some(std::path::PathBuf::from("~/scripts/check.sh"));
        let tilde_payload = build_upsert_payload(&with_tilde, base_now).unwrap();
        assert_eq!(tilde_payload["checkScriptFile"], "~/scripts/check.sh");

        // Error cases for upsert.
        let mut both = base_upsert();
        both.check_cmd = Some("echo NO_ACTION".to_string());
        both.check_script_file = Some(std::path::PathBuf::from("/tmp/check.sh"));
        assert!(build_upsert_payload(&both, base_now).is_err());

        let mut timeout_only = base_upsert();
        timeout_only.check_timeout_secs = Some(30);
        assert!(build_upsert_payload(&timeout_only, base_now).is_err());

        let mut empty_cmd = base_upsert();
        empty_cmd.check_cmd = Some("   ".to_string());
        assert!(build_upsert_payload(&empty_cmd, base_now).is_err());

        let mut empty_file = base_upsert();
        empty_file.check_script_file = Some(std::path::PathBuf::from(""));
        assert!(build_upsert_payload(&empty_file, base_now).is_err());

        let mut zero_timeout = base_upsert();
        zero_timeout.check_cmd = Some("echo NO_ACTION".to_string());
        zero_timeout.check_timeout_secs = Some(0);
        assert!(build_upsert_payload(&zero_timeout, base_now).is_err());

        // Update patch builder cases.
        let base_update = || AgentScheduleUpdateArgs {
            id: "sched-1".to_string(),
            name: None,
            prompt: None,
            cron: None,
            timezone: None,
            every: None,
            at: None,
            delay_in: None,
            session_mode: None,
            delivery: None,
            misfire: None,
            runner: None,
            model: None,
            effort: None,
            check_cmd: None,
            check_script_file: None,
            check_timeout_secs: None,
            clear_check: false,
            timeout_secs: None,
            max_runs: None,
            max_failures: None,
            json: true,
        };

        let mut clear = base_update();
        clear.clear_check = true;
        assert_eq!(
            build_update_patch(&clear, base_now).unwrap()["clearCheck"],
            true
        );

        let mut empty_clear = base_update();
        empty_clear.check_cmd = Some("".to_string());
        assert_eq!(
            build_update_patch(&empty_clear, base_now).unwrap()["clearCheck"],
            true
        );

        let mut empty_file_clear = base_update();
        empty_file_clear.check_script_file = Some(std::path::PathBuf::from(""));
        assert_eq!(
            build_update_patch(&empty_file_clear, base_now).unwrap()["clearCheck"],
            true
        );

        let abs_gate = std::env::temp_dir().join("gate.sh");
        let mut set_file = base_update();
        set_file.check_script_file = Some(abs_gate.clone());
        set_file.check_timeout_secs = Some(90);
        set_file.delivery = Some("on_failure_only".to_string());
        let file_patch = build_update_patch(&set_file, base_now).unwrap();
        assert_eq!(
            file_patch["checkScriptFile"],
            abs_gate.display().to_string()
        );
        assert_eq!(file_patch["checkTimeoutSecs"], 90);
        assert_eq!(file_patch["deliveryMode"], "on_failure_only");

        let mut bad_clear_combo = base_update();
        bad_clear_combo.clear_check = true;
        bad_clear_combo.check_cmd = Some("echo hi".to_string());
        assert!(build_update_patch(&bad_clear_combo, base_now).is_err());

        let mut bad_both = base_update();
        bad_both.check_cmd = Some("echo hi".to_string());
        bad_both.check_script_file = Some(std::path::PathBuf::from("/tmp/gate.sh"));
        assert!(build_update_patch(&bad_both, base_now).is_err());

        let mut bad_zero_timeout = base_update();
        bad_zero_timeout.check_timeout_secs = Some(0);
        assert!(build_update_patch(&bad_zero_timeout, base_now).is_err());
    }
}
