use std::path::PathBuf;

use colored::Colorize;
use serde_json::{json, Value};

use bifrost_core::{BifrostError, Result};

pub(crate) struct SpawnCommandArgs {
    pub prompt: String,
    pub name: Option<String>,
    pub runner: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cwd: Option<PathBuf>,
    pub worktree: bool,
    pub branch: Option<String>,
    pub device: Option<String>,
    pub provider: Option<String>,
    pub parent_session: Option<String>,
    pub receive_id_type: Option<String>,
    pub receive_id: Option<String>,
    pub reply_to: Option<String>,
    pub reply_in_thread: bool,
    pub thread_id: Option<String>,
    pub silent: bool,
    pub no_notify: bool,
    pub timeout_secs: Option<u64>,
    pub raw_json: bool,
}

pub(crate) fn manager_url(host: &str, port: u16, path: &str) -> String {
    super::client::api_url_with_host(host, port, &format!("/im-gateway/manager{path}"))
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

fn manager_request(
    agent: &bifrost_core::admin_http::Agent,
    method: &str,
    url: &str,
) -> bifrost_core::admin_http::Request {
    const HEADER: &str = "x-bifrost-mailbox-capability";
    let Some((authority, path)) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .and_then(|u| u.split_once('/'))
    else {
        return super::client::authenticated_request(agent, method, url);
    };
    if !path.starts_with("_bifrost/api/im-gateway/manager/mailbox") {
        return super::client::authenticated_request(agent, method, url);
    }
    let local = authority
        .rsplit_once(':')
        .filter(|(host, _)| {
            url.starts_with("http://") && matches!(*host, "127.0.0.1" | "localhost" | "[::1]")
        })
        .and_then(|(_, port)| port.parse::<u16>().ok());
    let scoped = [
        "BIFROST_MANAGER_TASK_ID",
        "BIFROST_MANAGER_SESSION",
        "BIFROST_WORKER_RELAY",
        "BIFROST_MAILBOX_CAPABILITY",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some());
    if scoped {
        let token = local
            .and_then(|_| std::env::var("BIFROST_MAILBOX_CAPABILITY").ok())
            .unwrap_or_else(|| "unavailable".into());
        return agent.request(method, url).set(HEADER, &token);
    }
    if let Some(token) = local.and_then(|port| {
        std::fs::read_to_string(
            bifrost_storage::data_dir()
                .join("admin")
                .join(format!("mailbox-{port}.key")),
        )
        .ok()
    }) {
        return agent.request(method, url).set(HEADER, token.trim());
    }
    super::client::authenticated_request(agent, method, url)
}

pub(crate) fn http_get_json(url: &str, context: &str) -> Result<Value> {
    let agent = bifrost_core::direct_ureq_agent_builder()
        .redirects(0)
        .build();
    let res = manager_request(&agent, "GET", url).call();
    parse_ureq_response(res, context)
}

pub(crate) fn http_post_json(url: &str, body: &Value, context: &str) -> Result<Value> {
    let agent = bifrost_core::direct_ureq_agent_builder()
        .redirects(0)
        .build();
    let res = manager_request(&agent, "POST", url).send_json(body);
    parse_ureq_response(res, context)
}

fn http_delete_json(url: &str, body: &Value, context: &str) -> Result<Value> {
    let agent = bifrost_core::direct_ureq_agent();
    let res = super::client::authenticated_request(&agent, "DELETE", url).send_json(body);
    parse_ureq_response(res, context)
}

pub(crate) fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
    );
}

pub(crate) fn build_spawn_payload(args: &SpawnCommandArgs) -> Value {
    let mut body = json!({
        "prompt": args.prompt,
        "worktree": args.worktree,
        "notifyParent": !args.no_notify,
    });
    if args.silent {
        body["silent"] = json!(true);
    }
    if let Some(v) = args.name.as_deref() {
        body["name"] = json!(v);
    }
    if let Some(v) = args.runner.as_deref() {
        body["runnerId"] = json!(v);
    }
    if let Some(v) = args.model.as_deref() {
        body["model"] = json!(v);
    }
    if let Some(v) = args.effort.as_deref() {
        body["reasoningEffort"] = json!(v);
    }
    if let Some(v) = args.cwd.as_ref() {
        body["workDir"] = json!(v.display().to_string());
    }
    if let Some(v) = args.branch.as_deref() {
        body["branch"] = json!(v);
    }
    if let Some(v) = args.device.as_deref() {
        body["device"] = json!(v);
    }
    if let Some(v) = args.provider.as_deref() {
        body["providerId"] = json!(v);
    }
    if let Some(v) = args.parent_session.as_deref() {
        body["parentSessionKey"] = json!(v);
    }
    if let Some(v) = args.receive_id_type.as_deref() {
        body["receiveIdType"] = json!(v);
    }
    if let Some(v) = args.receive_id.as_deref() {
        body["receiveId"] = json!(v);
    }
    if let Some(v) = args.reply_to.as_deref() {
        body["replyToMessageId"] = json!(v);
    }
    if args.reply_in_thread {
        body["replyInThread"] = json!(true);
    }
    if let Some(v) = args.thread_id.as_deref() {
        body["threadId"] = json!(v);
    }
    if let Some(v) = args.timeout_secs {
        body["timeoutSecs"] = json!(v);
    }
    body
}

pub(crate) fn handle_agent_spawn(host: &str, port: u16, args: SpawnCommandArgs) -> Result<()> {
    let mut payload = build_spawn_payload(&args);
    let url = manager_url(host, port, "/tasks/spawn");
    let value = if let Some(token) = std::env::var("BIFROST_PLUGIN_AGENT_TOKEN")
        .ok()
        .filter(|_| host == "127.0.0.1" && args.device.is_none() && !super::client::is_active())
    {
        // These are routing hints only. The server independently checks both
        // against the issuing Manager's credential before delegating.
        for (field, variable) in [
            ("providerId", "BIFROST_MANAGER_PROVIDER"),
            ("parentSessionKey", "BIFROST_MANAGER_SESSION"),
        ] {
            if payload.get(field).is_none() {
                if let Ok(value) = std::env::var(variable) {
                    payload[field] = json!(value);
                }
            }
        }
        let agent = bifrost_core::direct_ureq_agent_builder()
            .redirects(0)
            .timeout(std::time::Duration::from_secs(30))
            .build();
        parse_ureq_response(
            agent
                .post(&url)
                .set("X-Bifrost-Plugin", &token)
                .send_json(&payload),
            "spawn managed worker",
        )?
    } else {
        http_post_json(&url, &payload, "spawn managed worker")?
    };
    if args.raw_json {
        print_json(&value);
        return Ok(());
    }
    let task = &value["task"];
    let task_id = task["taskId"].as_str().unwrap_or("-");
    let name = task["name"].as_str().unwrap_or("-");
    let runner = task["runnerId"].as_str().unwrap_or("-");
    let cwd = task["workDir"].as_str().unwrap_or("-");
    println!(
        "{} Spawned worker {} ({}) runner={} cwd={}",
        "✓".bright_green(),
        task_id.bright_cyan().bold(),
        name,
        runner,
        cwd
    );
    if let Some(model) = task["model"].as_str() {
        println!("  model:           {}", model);
    }
    if let Some(effort) = task["reasoningEffort"].as_str() {
        println!("  effort:          {}", effort);
    }
    if let Some(branch) = task["worktreeBranch"].as_str() {
        println!("  worktree branch: {}", branch.bright_yellow());
    }
    if let Some(device) = task["deviceName"].as_str() {
        println!("  remote device:   {}", device.bright_magenta());
    }
    if let Some(card_id) = task["progressCardMessageId"].as_str() {
        println!("  progress card:   {}", card_id);
    }
    Ok(())
}

#[derive(Debug, Default)]
pub(crate) struct AgentListArgs {
    pub provider: Option<String>,
    pub parent_session: Option<String>,
    pub status: Option<String>,
    pub runner: Option<String>,
    pub search: Option<String>,
    pub include_archived: bool,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub view: Option<String>,
    pub full: bool,
    pub status_only: bool,
    pub raw_json: bool,
}

fn resolve_agent_list_view(args: &AgentListArgs) -> Result<&'static str> {
    if args.full && args.status_only {
        return Err(BifrostError::Config(
            "--full and --status-only are mutually exclusive; specify at most one".to_string(),
        ));
    }
    if let Some(view) = args.view.as_deref() {
        if args.full || args.status_only {
            return Err(BifrostError::Config(
                "--view cannot be combined with --full or --status-only".to_string(),
            ));
        }
        return match view.trim().to_ascii_lowercase().as_str() {
            "compact" => Ok("compact"),
            "full" => Ok("full"),
            "status" => Ok("status"),
            other => Err(BifrostError::Config(format!(
                "invalid --view '{other}'; expected compact, full, or status"
            ))),
        };
    }
    if args.full {
        Ok("full")
    } else if args.status_only {
        Ok("status")
    } else {
        Ok("compact")
    }
}

fn build_agent_list_path(args: &AgentListArgs) -> Result<(String, &'static str)> {
    let view = resolve_agent_list_view(args)?;
    let mut query = vec![format!("view={view}")];
    if let Some(p) = args
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(format!("provider_id={}", urlencoding::encode(p)));
    }
    if let Some(parent) = args
        .parent_session
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(format!(
            "parent_session_key={}",
            urlencoding::encode(parent)
        ));
    }
    if let Some(st) = args
        .status
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(format!("status={}", urlencoding::encode(st)));
    }
    if let Some(runner) = args
        .runner
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(format!("runner={}", urlencoding::encode(runner)));
    }
    if let Some(search) = args
        .search
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        query.push(format!("search={}", urlencoding::encode(search)));
    }
    if args.include_archived {
        query.push("include_archived=true".to_string());
    }
    if let Some(n) = args.limit {
        query.push(format!("limit={n}"));
    }
    if let Some(off) = args.offset {
        query.push(format!("offset={off}"));
    }
    Ok((format!("/tasks?{}", query.join("&")), view))
}

fn format_counts_summary(value: &Value) -> Option<String> {
    let counts = value["countsByStatus"].as_object()?;
    if counts.is_empty() {
        return None;
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(status, count)| format!("{status}={}", count.as_u64().unwrap_or(0)))
        .collect();
    Some(parts.join(", "))
}

fn format_agent_list_text(value: &Value, view: &str) -> String {
    let mut lines = Vec::new();
    let tasks = value["tasks"].as_array().cloned().unwrap_or_default();
    let total = value["total"].as_u64().unwrap_or(tasks.len() as u64) as usize;
    let offset = value["offset"].as_u64().unwrap_or(0) as usize;
    let returned = value["returned"].as_u64().unwrap_or(tasks.len() as u64) as usize;
    let has_more = value["hasMore"].as_bool().unwrap_or(false);
    let counts_summary = format_counts_summary(value);

    if view == "status" {
        match counts_summary.as_deref() {
            Some(summary) => lines.push(format!("Summary: total={total} ({summary})")),
            None => lines.push(format!("Summary: total={total}")),
        }
        if tasks.is_empty() {
            if total > 0 && offset >= total {
                lines.push(format!(
                    "No managed worker tasks on this page (offset={offset}, total={total})."
                ));
            } else {
                lines.push("No managed worker tasks found.".to_string());
            }
            return lines.join("\n");
        }
        lines.push(format!(
            "{:<16} {:<12} {:<14} {}",
            "TASK_ID", "STATUS", "RUNNER", "NAME"
        ));
        lines.push("─".repeat(72));
        for task in &tasks {
            let task_id = task["taskId"].as_str().unwrap_or("-");
            let st = task["status"].as_str().unwrap_or("-");
            let runner = task["runnerId"].as_str().unwrap_or("-");
            let name = task["name"].as_str().unwrap_or("-");
            lines.push(format!(
                "{:<16} {:<12} {:<14} {}",
                task_id, st, runner, name
            ));
        }
    } else {
        if tasks.is_empty() {
            if total > 0 && offset >= total {
                lines.push(format!(
                    "No managed worker tasks on this page (offset={offset}, total={total})."
                ));
            } else {
                lines.push("No managed worker tasks found.".to_string());
            }
            return lines.join("\n");
        }
        lines.push(format!(
            "{:<16} {:<12} {:<14} {:<14} {}",
            "TASK_ID", "STATUS", "PROVIDER", "RUNNER", "NAME / TARGET"
        ));
        lines.push("─".repeat(80));
        for task in &tasks {
            let task_id = task["taskId"].as_str().unwrap_or("-");
            let st = task["status"].as_str().unwrap_or("-");
            let pid = task["providerId"].as_str().unwrap_or("-");
            let runner = task["runnerId"].as_str().unwrap_or("-");
            let name = task["name"].as_str().unwrap_or("-");
            let extra = task["deviceName"]
                .as_str()
                .map(|d| format!(" [device:{d}]"))
                .or_else(|| {
                    task["worktreeBranch"]
                        .as_str()
                        .map(|b| format!(" [branch:{b}]"))
                })
                .unwrap_or_default();
            lines.push(format!(
                "{:<16} {:<12} {:<14} {:<14} {}{}",
                task_id, st, pid, runner, name, extra
            ));
            if view == "full" {
                if let Some(prompt) = task["prompt"].as_str().filter(|v| !v.trim().is_empty()) {
                    lines.push(format!("  prompt: {}", prompt.trim()));
                }
                if let Some(summary) = task["summary"].as_str().filter(|v| !v.trim().is_empty()) {
                    lines.push(format!("  summary: {}", summary.trim()));
                }
            }
        }
    }

    if has_more || offset > 0 || total > returned || counts_summary.is_some() {
        let start = if returned == 0 { 0 } else { offset + 1 };
        let end = offset + returned;
        let mut footer = format!("Showing {start}-{end} of {total} tasks");
        if let Some(summary) = counts_summary.as_deref() {
            if view != "status" {
                footer.push_str(&format!(" ({summary})"));
            }
        }
        if has_more {
            let next_offset = offset + returned;
            if let Some(limit) = value["limit"].as_u64() {
                footer.push_str(&format!(
                    " | next page: --offset {next_offset} --limit {limit}"
                ));
            } else {
                footer.push_str(&format!(" | next page: --offset {next_offset}"));
            }
        }
        lines.push(footer);
    }

    lines.join("\n")
}

pub(crate) fn handle_agent_list(host: &str, port: u16, args: AgentListArgs) -> Result<()> {
    let (suffix, view) = build_agent_list_path(&args)?;
    let value = http_get_json(&manager_url(host, port, &suffix), "list managed workers")?;
    if args.raw_json {
        print_json(&value);
        return Ok(());
    }
    let rendered = format_agent_list_text(&value, view);
    for line in rendered.lines() {
        println!("{line}");
    }
    Ok(())
}

pub(crate) fn handle_agent_status(
    host: &str,
    port: u16,
    task_id: &str,
    raw_json: bool,
) -> Result<()> {
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}", urlencoding::encode(task_id)),
    );
    let value = http_get_json(&url, "inspect managed worker status")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let task = &value["task"];
    println!(
        "Task:     {} ({})",
        task["taskId"]
            .as_str()
            .unwrap_or(task_id)
            .bright_cyan()
            .bold(),
        task["name"].as_str().unwrap_or("-")
    );
    println!("Status:   {}", task["status"].as_str().unwrap_or("-"));
    println!("Provider: {}", task["providerId"].as_str().unwrap_or("-"));
    println!(
        "Runner:   {} ({})",
        task["runnerId"].as_str().unwrap_or("-"),
        task["adapter"].as_str().unwrap_or("-")
    );
    if let Some(model) = task["model"].as_str() {
        println!("Model:    {model}");
    }
    if let Some(effort) = task["reasoningEffort"].as_str() {
        println!("Effort:   {effort}");
    }
    println!(
        "Session:  {}",
        task["workerSessionKey"].as_str().unwrap_or("-")
    );
    println!("WorkDir:  {}", task["workDir"].as_str().unwrap_or("-"));
    if let Some(branch) = task["worktreeBranch"].as_str() {
        println!("Branch:   {branch}");
    }
    if let Some(device) = task["deviceName"].as_str() {
        println!("Device:   {device}");
    }
    if let Some(card_id) = task["progressCardMessageId"].as_str() {
        println!("Card ID:  {card_id}");
    }
    if let Some(queued) = value["queuedFollowUpCount"].as_u64().filter(|n| *n > 0) {
        println!("Queued:   {queued} follow-up message(s)");
    }
    if let Some(summary) = task["summary"].as_str() {
        println!("\nSummary:\n{summary}");
    }
    if let Some(err) = task["error"].as_str() {
        println!("\nError:\n{}", err.bright_red());
    }
    Ok(())
}

pub(crate) fn handle_agent_result(
    host: &str,
    port: u16,
    task_id: &str,
    run: &str,
    offset: usize,
    limit: Option<usize>,
    raw_json: bool,
) -> Result<()> {
    let mut url = manager_url(
        host,
        port,
        &format!(
            "/tasks/{}/result?run={}&offset={offset}",
            urlencoding::encode(task_id),
            urlencoding::encode(run)
        ),
    );
    if let Some(limit) = limit {
        url.push_str(&format!("&limit={limit}"));
    }
    let value = http_get_json(&url, "read worker result")?;
    if raw_json {
        print_json(&value);
    } else {
        let content = value["content"]
            .as_str()
            .ok_or_else(|| BifrostError::Parse("missing worker result content".into()))?;
        print!("{content}");
    }
    Ok(())
}

pub(crate) fn handle_agent_logs(
    host: &str,
    port: u16,
    task_id: &str,
    limit: usize,
    raw_json: bool,
) -> Result<()> {
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/logs?limit={limit}", urlencoding::encode(task_id)),
    );
    let value = http_get_json(&url, "fetch managed worker logs")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let events = value["events"].as_array().cloned().unwrap_or_default();
    if events.is_empty() {
        println!("{}", "No events recorded for this worker yet.".dimmed());
        return Ok(());
    }
    for ev in events {
        let etype = ev["eventType"].as_str().unwrap_or("event");
        let title = ev["title"].as_str().unwrap_or("");
        let content = ev["content"].as_str().unwrap_or("");
        if title.is_empty() {
            println!("[{}] {}", etype.bright_cyan(), content);
        } else {
            println!("[{} · {}] {}", etype.bright_cyan(), title, content);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_agent_send(
    host: &str,
    port: u16,
    task_id: &str,
    message: &str,
    mode: &str,
    model: Option<String>,
    effort: Option<String>,
    timeout_secs: Option<u64>,
    raw_json: bool,
) -> Result<()> {
    let mut payload = json!({
        "message": message,
        "mode": mode,
    });
    if let Some(m) = model.as_deref() {
        payload["model"] = json!(m);
    }
    if let Some(e) = effort.as_deref() {
        payload["reasoningEffort"] = json!(e);
    }
    if let Some(t) = timeout_secs {
        payload["timeoutSecs"] = json!(t);
    }
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/send", urlencoding::encode(task_id)),
    );
    let value = http_post_json(&url, &payload, "send message to managed worker")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let delivery = value["delivery"].as_str().unwrap_or("started");
    if let Some(pos) = value["queuePosition"].as_u64() {
        println!(
            "{} Queued follow-up for worker {} (delivery={}, position=#{}).",
            "✓".bright_green(),
            task_id.bright_cyan(),
            delivery,
            pos
        );
    } else {
        println!(
            "{} Dispatched message to worker {} (delivery={}).",
            "✓".bright_green(),
            task_id.bright_cyan(),
            delivery
        );
    }
    Ok(())
}

pub(crate) fn handle_agent_guide_task(
    host: &str,
    port: u16,
    task_id: &str,
    message: &str,
    raw_json: bool,
) -> Result<()> {
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/guide", urlencoding::encode(task_id)),
    );
    let value = http_post_json(&url, &json!({ "message": message }), "guide managed worker")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    println!(
        "{} Guided running worker {} ({}).",
        "✓".bright_green(),
        task_id.bright_cyan(),
        value["delivery"].as_str().unwrap_or("steered")
    );
    Ok(())
}

pub(crate) fn handle_agent_stop(
    host: &str,
    port: u16,
    task_id: &str,
    raw_json: bool,
) -> Result<()> {
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/stop", urlencoding::encode(task_id)),
    );
    let value = http_post_json(&url, &json!({}), "stop managed worker")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    println!(
        "{} Stopped worker {}.",
        "✓".bright_green(),
        task_id.bright_cyan()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_agent_retry(
    host: &str,
    port: u16,
    task_id: &str,
    prompt: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    timeout_secs: Option<u64>,
    raw_json: bool,
) -> Result<()> {
    let mut payload = json!({});
    if let Some(p) = prompt.as_deref() {
        payload["prompt"] = json!(p);
    }
    if let Some(m) = model.as_deref() {
        payload["model"] = json!(m);
    }
    if let Some(e) = effort.as_deref() {
        payload["reasoningEffort"] = json!(e);
    }
    if let Some(t) = timeout_secs {
        payload["timeoutSecs"] = json!(t);
    }
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/retry", urlencoding::encode(task_id)),
    );
    let value = http_post_json(&url, &payload, "retry managed worker")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    println!(
        "{} Retried worker {}.",
        "✓".bright_green(),
        task_id.bright_cyan()
    );
    Ok(())
}

pub(crate) fn handle_agent_archive_finished(
    host: &str,
    port: u16,
    provider: Option<String>,
    cleanup_worktree: bool,
    raw_json: bool,
) -> Result<()> {
    let mut payload = json!({ "cleanupWorktree": cleanup_worktree });
    if let Some(pid) = provider.as_deref() {
        payload["providerId"] = json!(pid);
    }
    let url = manager_url(host, port, "/tasks/archive-finished");
    let value = http_post_json(&url, &payload, "batch archive finished workers")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let count = value["archivedCount"].as_u64().unwrap_or(0);
    let removed = value["worktreesRemoved"].as_u64().unwrap_or(0);
    println!(
        "{} Archived {} finished worker(s){}.",
        "✓".bright_green(),
        count,
        if removed > 0 {
            format!(" ({removed} worktree(s) removed)")
        } else {
            String::new()
        }
    );
    Ok(())
}

pub(crate) fn handle_agent_delete(
    host: &str,
    port: u16,
    task_id: &str,
    force: bool,
    cleanup_worktree: bool,
    raw_json: bool,
) -> Result<()> {
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}", urlencoding::encode(task_id)),
    );
    let value = http_delete_json(
        &url,
        &json!({ "force": force, "cleanupWorktree": cleanup_worktree }),
        "delete managed worker",
    )?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let removed = value["worktreeRemoved"].as_bool().unwrap_or(false);
    println!(
        "{} Deleted worker {}{}.",
        "✓".bright_green(),
        task_id.bright_cyan(),
        if removed {
            " (worktree cleaned up)"
        } else {
            ""
        }
    );
    Ok(())
}

pub(crate) fn handle_agent_wait(
    host: &str,
    port: u16,
    task_id: &str,
    timeout_secs: u64,
    raw_json: bool,
) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout_secs.max(1));
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}", urlencoding::encode(task_id)),
    );
    loop {
        let value = http_get_json(&url, "wait for managed worker")?;
        let status = value["task"]["status"].as_str().unwrap_or("");
        let is_done = matches!(
            status,
            "completed" | "failed" | "stopped" | "archived" | "needs_input"
        );
        if is_done {
            if raw_json {
                print_json(&value);
            } else {
                println!(
                    "{} Worker {} reached status '{}'.",
                    "✓".bright_green(),
                    task_id.bright_cyan(),
                    status
                );
                if let Some(summary) = value["task"]["summary"].as_str() {
                    println!("\n{summary}");
                }
                if let Some(err) = value["task"]["error"].as_str() {
                    println!("\n{}", err.bright_red());
                }
            }
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(BifrostError::Config(format!(
                "timed out after {timeout_secs}s waiting for worker '{task_id}' (last status='{status}')"
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
}

pub(crate) fn handle_agent_archive(
    host: &str,
    port: u16,
    task_id: &str,
    cleanup_worktree: bool,
    raw_json: bool,
) -> Result<()> {
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/archive", urlencoding::encode(task_id)),
    );
    let value = http_post_json(
        &url,
        &json!({ "cleanupWorktree": cleanup_worktree }),
        "archive managed worker",
    )?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let removed = value["worktreeRemoved"].as_bool().unwrap_or(false);
    println!(
        "{} Archived worker {}{}.",
        "✓".bright_green(),
        task_id.bright_cyan(),
        if removed {
            " (worktree cleaned up)"
        } else {
            ""
        }
    );
    Ok(())
}

pub(crate) fn handle_agent_ask(
    host: &str,
    port: u16,
    task_id: &str,
    question: &str,
    options: Vec<String>,
    raw_json: bool,
) -> Result<()> {
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/ask", urlencoding::encode(task_id)),
    );
    let value = http_post_json(
        &url,
        &json!({ "question": question, "options": options }),
        "request user decision for managed worker",
    )?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    println!(
        "{} Worker {} marked needs_input and decision card dispatched.",
        "✓".bright_green(),
        task_id.bright_cyan()
    );
    Ok(())
}

pub(crate) fn handle_agent_answer(
    host: &str,
    port: u16,
    task_id: &str,
    option_index: Option<usize>,
    answer: Option<String>,
    raw_json: bool,
) -> Result<()> {
    let mut payload = json!({});
    if let Some(idx) = option_index {
        payload["optionIndex"] = json!(idx);
    }
    if let Some(ans) = answer {
        payload["answer"] = json!(ans);
    }
    let url = manager_url(
        host,
        port,
        &format!("/tasks/{}/answer", urlencoding::encode(task_id)),
    );
    let value = http_post_json(&url, &payload, "answer pending worker question")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    println!(
        "{} Forwarded decision '{}' to worker {} (delivery={}).",
        "✓".bright_green(),
        value["choice"].as_str().unwrap_or(""),
        task_id.bright_cyan(),
        value["delivery"].as_str().unwrap_or("started")
    );
    Ok(())
}

pub(crate) fn handle_agent_sessions(
    host: &str,
    port: u16,
    adapter: Option<String>,
    limit: usize,
    raw_json: bool,
) -> Result<()> {
    let mut query = vec![format!("limit={limit}")];
    if let Some(a) = adapter.as_deref() {
        query.push(format!("adapter={}", urlencoding::encode(a)));
    }
    let url = manager_url(host, port, &format!("/local-sessions?{}", query.join("&")));
    let value = http_get_json(&url, "discover local external CLI sessions")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let sessions = value["sessions"].as_array().cloned().unwrap_or_default();
    if sessions.is_empty() {
        println!("{}", "No local CLI sessions discovered.".dimmed());
        return Ok(());
    }
    println!(
        "{:<13} {:<24} {:<20} {}",
        "ADAPTER".bold(),
        "SESSION_ID".bold(),
        "UPDATED".bold(),
        "TITLE".bold()
    );
    println!("{}", "─".repeat(88));
    for item in sessions {
        println!(
            "{:<13} {:<24} {:<20} {}",
            item["adapter"].as_str().unwrap_or("-"),
            item["id"].as_str().unwrap_or("-"),
            item["datetime"].as_str().unwrap_or("-"),
            item["title"].as_str().unwrap_or("-"),
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_agent_adopt(
    host: &str,
    port: u16,
    external_session_id: &str,
    adapter: &str,
    runner: Option<String>,
    cwd: Option<PathBuf>,
    name: Option<String>,
    provider: Option<String>,
    parent_session: Option<String>,
    raw_json: bool,
) -> Result<()> {
    let mut payload = json!({
        "externalSessionId": external_session_id,
        "adapter": adapter,
    });
    if let Some(v) = runner {
        payload["runnerId"] = json!(v);
    }
    if let Some(v) = cwd {
        payload["workDir"] = json!(v.display().to_string());
    }
    if let Some(v) = name {
        payload["name"] = json!(v);
    }
    if let Some(v) = provider {
        payload["providerId"] = json!(v);
    }
    if let Some(v) = parent_session {
        payload["parentSessionKey"] = json!(v);
    }
    let url = manager_url(host, port, "/tasks/adopt");
    let value = http_post_json(&url, &payload, "adopt local CLI session")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let task_id = value["task"]["taskId"].as_str().unwrap_or("-");
    println!(
        "{} Adopted {} session '{}' as managed worker {}.",
        "✓".bright_green(),
        adapter,
        external_session_id,
        task_id.bright_cyan().bold()
    );
    Ok(())
}

pub(crate) fn handle_agent_devices(host: &str, port: u16, raw_json: bool) -> Result<()> {
    let url = manager_url(host, port, "/devices");
    let value = http_get_json(&url, "list managed devices")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let devices = value["devices"].as_array().cloned().unwrap_or_default();
    println!(
        "{:<18} {:<20} {:<10} {:<10} {}",
        "DEVICE_ID".bold(),
        "NAME".bold(),
        "PLATFORM".bold(),
        "STATUS".bold(),
        "MODE".bold()
    );
    println!("{}", "─".repeat(78));
    for d in devices {
        let id = d["id"].as_str().unwrap_or("-");
        let short_id = if id.len() > 16 { &id[..16] } else { id };
        let name = d["deviceName"].as_str().unwrap_or("-");
        let platform = d["platform"].as_str().unwrap_or("-");
        let is_local = d["isLocal"].as_bool().unwrap_or(false);
        let expired = d["expired"].as_bool().unwrap_or(false);
        let status = if is_local {
            "local".bright_green().to_string()
        } else if expired {
            "expired".bright_red().to_string()
        } else {
            "ready".bright_cyan().to_string()
        };
        let mode = d["grantMode"].as_str().unwrap_or("-");
        println!(
            "{:<18} {:<20} {:<10} {:<10} {}",
            short_id, name, platform, status, mode
        );
    }
    Ok(())
}

pub(crate) fn handle_agent_workspaces(
    host: &str,
    port: u16,
    provider: Option<String>,
    raw_json: bool,
) -> Result<()> {
    let path = match provider.as_deref() {
        Some(pid) => format!("/workspaces/{}", urlencoding::encode(pid)),
        None => "/workspaces".to_string(),
    };
    let value = http_get_json(&manager_url(host, port, &path), "list manager workspaces")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    if let Some(ws) = value.get("workspace") {
        println!(
            "Provider:  {} ({})",
            ws["providerId"]
                .as_str()
                .unwrap_or("-")
                .bright_cyan()
                .bold(),
            ws["mode"].as_str().unwrap_or("manager")
        );
        println!("Workspace: {}", ws["workspacePath"].as_str().unwrap_or("-"));
        println!(
            "Tasks:     {} active / {} total",
            ws["activeTaskCount"].as_u64().unwrap_or(0),
            ws["totalTaskCount"].as_u64().unwrap_or(0)
        );
        return Ok(());
    }
    let list = value["workspaces"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("{}", "No IM provider workspaces configured.".dimmed());
        return Ok(());
    }
    println!(
        "{:<18} {:<10} {:<10} {}",
        "PROVIDER".bold(),
        "MODE".bold(),
        "ACTIVE".bold(),
        "WORKSPACE_PATH".bold()
    );
    println!("{}", "─".repeat(88));
    for ws in list {
        println!(
            "{:<18} {:<10} {:<10} {}",
            ws["providerId"].as_str().unwrap_or("-"),
            ws["mode"].as_str().unwrap_or("manager"),
            format!(
                "{}/{}",
                ws["activeTaskCount"].as_u64().unwrap_or(0),
                ws["maxConcurrency"].as_u64().unwrap_or(4)
            ),
            ws["workspacePath"].as_str().unwrap_or("-"),
        );
    }
    Ok(())
}

pub(crate) fn collect_followup_suggestions(items: &[String], positional: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in items.iter().chain(positional.iter()) {
        let cleaned = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.is_empty() {
            continue;
        }
        if seen.insert(cleaned.clone()) {
            out.push(cleaned);
            if out.len() >= 3 {
                break;
            }
        }
    }
    out
}

pub(crate) fn handle_agent_followups(
    host: &str,
    port: u16,
    action: crate::cli::AgentFollowupsCommands,
) -> Result<()> {
    use crate::cli::AgentFollowupsCommands;
    match action {
        AgentFollowupsCommands::Set {
            provider,
            session,
            items,
            suggestions,
            ttl_secs,
            json,
        } => handle_agent_followups_set(
            host,
            port,
            &provider,
            &session,
            &items,
            &suggestions,
            ttl_secs,
            json,
        ),
        AgentFollowupsCommands::Recommend {
            provider,
            session,
            limit,
            json,
        } => handle_agent_followups_recommend(host, port, &provider, session, limit, json),
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_agent_followups_set(
    host: &str,
    port: u16,
    provider: &str,
    session: &str,
    items: &[String],
    positional: &[String],
    ttl_secs: Option<u64>,
    raw_json: bool,
) -> Result<()> {
    let provider = provider.trim();
    let session = session.trim();
    if provider.is_empty() {
        return Err(BifrostError::Config(
            "--provider cannot be empty".to_string(),
        ));
    }
    if session.is_empty() {
        return Err(BifrostError::Config(
            "--session cannot be empty".to_string(),
        ));
    }
    let suggestions = collect_followup_suggestions(items, positional);
    if suggestions.is_empty() {
        return Err(BifrostError::Config(
            "at least one non-empty follow-up suggestion is required (pass positional items or --item)".to_string(),
        ));
    }
    let mut payload = json!({
        "providerId": provider,
        "sessionKey": session,
        "suggestions": suggestions,
    });
    if let Some(ttl) = ttl_secs {
        payload["ttlSecs"] = json!(ttl);
    }
    let value = http_post_json(
        &manager_url(host, port, "/followups"),
        &payload,
        "set smart follow-up suggestions",
    )?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let saved = value["suggestions"].as_array().cloned().unwrap_or_default();
    println!(
        "{} Registered {} follow-up suggestion(s) for {}/{} (ttl={}s):",
        "✓".bright_green(),
        saved.len(),
        provider.bright_cyan(),
        session,
        value["ttlSecs"].as_u64().unwrap_or(300)
    );
    for (idx, item) in saved.iter().enumerate() {
        println!("  {}. {}", idx + 1, item.as_str().unwrap_or("-"));
    }
    Ok(())
}

pub(crate) fn handle_agent_followups_recommend(
    host: &str,
    port: u16,
    provider: &str,
    session: Option<String>,
    limit: Option<usize>,
    raw_json: bool,
) -> Result<()> {
    let provider = provider.trim();
    if provider.is_empty() {
        return Err(BifrostError::Config(
            "--provider cannot be empty".to_string(),
        ));
    }
    let mut query = vec![format!("provider_id={}", urlencoding::encode(provider))];
    if let Some(sk) = session.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
        query.push(format!("session_key={}", urlencoding::encode(sk)));
    }
    if let Some(n) = limit {
        query.push(format!("limit={n}"));
    }
    let path = format!("/followups/recommend?{}", query.join("&"));
    let value = http_get_json(
        &manager_url(host, port, &path),
        "recommend smart follow-up suggestions",
    )?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    println!(
        "Provider: {} (tasks: {} needs_input, {} running, {} failed, {} completed | {} active schedules)",
        value["providerId"]
            .as_str()
            .unwrap_or(provider)
            .bright_cyan()
            .bold(),
        value["taskCounts"]["needsInput"].as_u64().unwrap_or(0),
        value["taskCounts"]["running"].as_u64().unwrap_or(0),
        value["taskCounts"]["failed"].as_u64().unwrap_or(0),
        value["taskCounts"]["completed"].as_u64().unwrap_or(0),
        value["activeSchedules"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0),
    );
    let suggested = value["suggestedFollowUps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    println!("Suggested follow-ups:");
    for (idx, item) in suggested.iter().enumerate() {
        println!("  {}. {}", idx + 1, item.as_str().unwrap_or("-"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn mailbox_cli_credentials_are_scoped_to_local_authority() {
        let marker = "BIFROST_MAILBOX_CREDENTIAL_TEST";
        if std::env::var_os(marker).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("mailbox_cli_credentials_are_scoped_to_local_authority")
                .env(marker, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let root = tempfile::tempdir().unwrap();
        std::env::set_var("BIFROST_DATA_DIR", root.path());
        std::fs::create_dir(root.path().join("admin")).unwrap();
        std::fs::write(root.path().join("admin/mailbox-32123.key"), "synthetic").unwrap();
        let agent = bifrost_core::direct_ureq_agent();
        let get = |host: &str| {
            manager_request(
                &agent,
                "GET",
                &format!("http://{host}:32123/_bifrost/api/im-gateway/manager/mailbox"),
            )
            .header("x-bifrost-mailbox-capability")
            .map(str::to_string)
        };
        assert_eq!(get("127.0.0.1").as_deref(), Some("synthetic"));
        assert_eq!(get("example.invalid"), None);
        std::env::set_var("BIFROST_MANAGER_SESSION", "fs:owner");
        assert_eq!(get("127.0.0.1").as_deref(), Some("unavailable"));
        std::env::set_var("BIFROST_MAILBOX_CAPABILITY", "scoped");
        assert_eq!(get("127.0.0.1").as_deref(), Some("scoped"));
        assert_eq!(get("example.invalid").as_deref(), Some("unavailable"));
    }

    fn spawn_mock_manager_http_server(
        responses: Vec<(u16, String)>,
    ) -> (u16, thread::JoinHandle<()>) {
        use std::io::{BufRead, BufReader};
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock http");
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for (status, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0
                        || line == "\r\n"
                        || line == "\n"
                    {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if content_length > 0 {
                    let mut req_body = vec![0u8; content_length];
                    let _ = reader.read_exact(&mut req_body);
                }
                let reason = match status {
                    200 => "OK",
                    201 => "Created",
                    202 => "Accepted",
                    400 => "Bad Request",
                    404 => "Not Found",
                    _ => "Error",
                };
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });
        (port, handle)
    }

    #[test]
    fn build_spawn_payload_serializes_all_three_phase_options() {
        let payload = build_spawn_payload(&SpawnCommandArgs {
            prompt: "Run checks".to_string(),
            name: Some("CI Check".to_string()),
            runner: Some("Codex".to_string()),
            model: Some("gpt-5.4".to_string()),
            effort: Some("high".to_string()),
            cwd: Some(PathBuf::from("/tmp/repo")),
            worktree: true,
            branch: Some("feat/ci-check".to_string()),
            device: Some("sg-server".to_string()),
            provider: Some("feishu-main".to_string()),
            parent_session: Some("feishu-main:ou_1".to_string()),
            receive_id_type: Some("chat_id".to_string()),
            receive_id: Some("oc_1".to_string()),
            reply_to: Some("om_1".to_string()),
            reply_in_thread: true,
            thread_id: Some("omt_1".to_string()),
            silent: true,
            no_notify: true,
            timeout_secs: Some(120),
            raw_json: true,
        });
        assert_eq!(payload["prompt"], "Run checks");
        assert_eq!(payload["name"], "CI Check");
        assert_eq!(payload["runnerId"], "Codex");
        assert_eq!(payload["model"], "gpt-5.4");
        assert_eq!(payload["reasoningEffort"], "high");
        assert_eq!(payload["workDir"], "/tmp/repo");
        assert_eq!(payload["worktree"], true);
        assert_eq!(payload["branch"], "feat/ci-check");
        assert_eq!(payload["device"], "sg-server");
        assert_eq!(payload["providerId"], "feishu-main");
        assert_eq!(payload["parentSessionKey"], "feishu-main:ou_1");
        assert_eq!(payload["receiveIdType"], "chat_id");
        assert_eq!(payload["receiveId"], "oc_1");
        assert_eq!(payload["replyToMessageId"], "om_1");
        assert_eq!(payload["replyInThread"], true);
        assert_eq!(payload["threadId"], "omt_1");
        assert_eq!(payload["silent"], true);
        assert_eq!(payload["notifyParent"], false);
        assert_eq!(payload["timeoutSecs"], 120);
    }

    #[test]
    fn cli_handlers_cover_all_manager_commands_and_error_paths() {
        let task_json = json!({
            "taskId": "wt_cli1",
            "name": "CLI Worker",
            "status": "running",
            "providerId": "feishu-main",
            "runnerId": "Codex",
            "adapter": "codex",
            "model": "gpt-5.4",
            "reasoningEffort": "high",
            "workerSessionKey": "mgr-worker:feishu-main:wt_cli1",
            "workDir": "/tmp/repo",
            "worktreeBranch": "feat/cli",
            "deviceName": "sg-node",
            "progressCardMessageId": "om_card_1",
            "summary": "All good",
            "error": "minor warn"
        });
        let responses = vec![
            (202, json!({ "success": true, "task": task_json }).to_string()),
            (202, json!({ "success": true, "task": task_json }).to_string()),
            (200, json!({ "tasks": [task_json] }).to_string()),
            (200, json!({ "tasks": [] }).to_string()),
            (200, json!({ "tasks": [task_json] }).to_string()),
            (200, json!({ "task": task_json, "events": [] }).to_string()),
            (200, json!({ "task": task_json, "events": [] }).to_string()),
            (
                200,
                json!({
                    "taskId": "wt_cli1",
                    "status": "running",
                    "events": [
                        {"eventType": "spawned", "title": "init", "content": "started"},
                        {"eventType": "done", "content": "finished"}
                    ]
                })
                .to_string(),
            ),
            (200, json!({ "taskId": "wt_cli1", "events": [] }).to_string()),
            (
                202,
                json!({ "success": true, "delivery": "queued", "queuePosition": 1 }).to_string(),
            ),
            (200, json!({ "success": true, "delivery": "steered" }).to_string()),
            (200, json!({ "success": true, "aborted": true }).to_string()),
            (202, json!({ "success": true, "delivery": "retried" }).to_string()),
            (200, json!({ "success": true, "worktreeRemoved": true }).to_string()),
            (
                200,
                json!({ "success": true, "archivedCount": 2, "worktreesRemoved": 1 }).to_string(),
            ),
            (200, json!({ "success": true, "worktreeRemoved": true }).to_string()),
            (
                200,
                json!({
                    "task": {
                        "taskId": "wt_cli1",
                        "status": "completed",
                        "summary": "Done"
                    }
                })
                .to_string(),
            ),
            (200, json!({ "success": true }).to_string()),
            (200, json!({ "success": true, "choice": "Approve", "delivery": "started" }).to_string()),
            (
                200,
                json!({
                    "sessions": [{"adapter": "codex", "id": "s1", "datetime": "2026-12-24", "title": "Session 1"}]
                })
                .to_string(),
            ),
            (200, json!({ "sessions": [] }).to_string()),
            (201, json!({ "success": true, "task": task_json }).to_string()),
            (
                200,
                json!({
                    "devices": [
                        {"id": "local", "deviceName": "mac", "platform": "macos", "isLocal": true, "expired": false, "grantMode": "local"},
                        {"id": "client-1234567890abcdef", "deviceName": "sg", "platform": "linux", "isLocal": false, "expired": false, "grantMode": "permanent"},
                        {"id": "client-exp", "deviceName": "hk", "platform": "linux", "isLocal": false, "expired": true, "grantMode": "session"}
                    ]
                })
                .to_string(),
            ),
            (
                200,
                json!({
                    "workspaces": [{
                        "providerId": "feishu-main",
                        "mode": "manager",
                        "activeTaskCount": 1,
                        "maxConcurrency": 4,
                        "workspacePath": "/tmp/ws/feishu-main"
                    }]
                })
                .to_string(),
            ),
            (
                200,
                json!({
                    "workspace": {
                        "providerId": "feishu-main",
                        "mode": "manager",
                        "activeTaskCount": 1,
                        "totalTaskCount": 2,
                        "workspacePath": "/tmp/ws/feishu-main"
                    }
                })
                .to_string(),
            ),
            (404, json!({ "error": "Manager task not found" }).to_string()),
        ];

        let (port, handle) = spawn_mock_manager_http_server(responses);

        handle_agent_spawn(
            "127.0.0.1",
            port,
            SpawnCommandArgs {
                prompt: "hello".to_string(),
                name: Some("CLI Worker".to_string()),
                runner: Some("Codex".to_string()),
                model: Some("gpt-5.4".to_string()),
                effort: Some("high".to_string()),
                cwd: Some(PathBuf::from("/tmp/repo")),
                worktree: false,
                branch: None,
                device: None,
                provider: Some("feishu-main".to_string()),
                parent_session: None,
                receive_id_type: None,
                receive_id: None,
                reply_to: None,
                reply_in_thread: false,
                thread_id: None,
                silent: false,
                no_notify: false,
                timeout_secs: None,
                raw_json: false,
            },
        )
        .unwrap();
        handle_agent_spawn(
            "127.0.0.1",
            port,
            SpawnCommandArgs {
                prompt: "hello".to_string(),
                name: None,
                runner: None,
                model: None,
                effort: None,
                cwd: None,
                worktree: false,
                branch: None,
                device: None,
                provider: None,
                parent_session: None,
                receive_id_type: None,
                receive_id: None,
                reply_to: None,
                reply_in_thread: false,
                thread_id: None,
                silent: false,
                no_notify: false,
                timeout_secs: None,
                raw_json: true,
            },
        )
        .unwrap();

        handle_agent_list(
            "127.0.0.1",
            port,
            AgentListArgs {
                provider: Some("feishu-main".to_string()),
                parent_session: Some("feishu-main:ou_1".to_string()),
                status: Some("running".to_string()),
                runner: Some("codex".to_string()),
                search: Some("CLI".to_string()),
                include_archived: true,
                limit: Some(10),
                offset: Some(0),
                view: None,
                full: false,
                status_only: false,
                raw_json: false,
            },
        )
        .unwrap();
        handle_agent_list("127.0.0.1", port, AgentListArgs::default()).unwrap();
        handle_agent_list(
            "127.0.0.1",
            port,
            AgentListArgs {
                raw_json: true,
                ..Default::default()
            },
        )
        .unwrap();

        handle_agent_status("127.0.0.1", port, "wt_cli1", false).unwrap();
        handle_agent_status("127.0.0.1", port, "wt_cli1", true).unwrap();
        handle_agent_logs("127.0.0.1", port, "wt_cli1", 20, false).unwrap();
        handle_agent_logs("127.0.0.1", port, "wt_cli1", 20, false).unwrap();
        handle_agent_send(
            "127.0.0.1",
            port,
            "wt_cli1",
            "continue",
            "queue",
            Some("claude-sonnet-4-6".to_string()),
            Some("medium".to_string()),
            Some(60),
            false,
        )
        .unwrap();
        handle_agent_guide_task("127.0.0.1", port, "wt_cli1", "focus", false).unwrap();
        handle_agent_stop("127.0.0.1", port, "wt_cli1", false).unwrap();
        handle_agent_retry(
            "127.0.0.1",
            port,
            "wt_cli1",
            Some("try again".to_string()),
            Some("gpt-5.4".to_string()),
            Some("high".to_string()),
            Some(60),
            false,
        )
        .unwrap();
        handle_agent_archive("127.0.0.1", port, "wt_cli1", true, false).unwrap();
        handle_agent_archive_finished(
            "127.0.0.1",
            port,
            Some("feishu-main".to_string()),
            true,
            false,
        )
        .unwrap();
        handle_agent_delete("127.0.0.1", port, "wt_cli1", true, true, false).unwrap();
        handle_agent_wait("127.0.0.1", port, "wt_cli1", 5, false).unwrap();
        handle_agent_ask(
            "127.0.0.1",
            port,
            "wt_cli1",
            "Ship?",
            vec!["Yes".to_string(), "No".to_string()],
            false,
        )
        .unwrap();
        handle_agent_answer(
            "127.0.0.1",
            port,
            "wt_cli1",
            Some(0),
            Some("Approve".to_string()),
            false,
        )
        .unwrap();
        handle_agent_sessions("127.0.0.1", port, Some("codex".to_string()), 10, false).unwrap();
        handle_agent_sessions("127.0.0.1", port, None, 10, false).unwrap();
        handle_agent_adopt(
            "127.0.0.1",
            port,
            "s1",
            "codex",
            Some("Codex".to_string()),
            Some(PathBuf::from("/tmp/repo")),
            Some("Session 1".to_string()),
            Some("feishu-main".to_string()),
            Some("feishu-main:ou_1".to_string()),
            false,
        )
        .unwrap();
        handle_agent_devices("127.0.0.1", port, false).unwrap();
        handle_agent_workspaces("127.0.0.1", port, None, false).unwrap();
        handle_agent_workspaces("127.0.0.1", port, Some("feishu-main".to_string()), false).unwrap();

        let err = handle_agent_status("127.0.0.1", port, "wt_missing", false).unwrap_err();
        assert!(err.to_string().contains("404"));

        handle.join().unwrap();
    }

    #[test]
    fn worker_result_cli_requires_run_and_handles_pages_and_missing_results() {
        use crate::cli::{AgentCommands, Cli};
        use crate::commands::agent::handle_agent_command;
        use clap::Parser;
        assert!(Cli::try_parse_from(["bifrost", "agent", "result", "wt1"]).is_err());
        assert!(Cli::try_parse_from([
            "bifrost", "agent", "result", "wt1", "--run", "r1", "--offset", "1", "--limit", "2",
            "--json"
        ])
        .is_ok());
        let (port, server) = spawn_mock_manager_http_server(vec![
            (200, json!({"content":"first"}).to_string()),
            (200, json!({"content":"🌱乙","nextOffset":3}).to_string()),
            (404, json!({"error":"unknown result"}).to_string()),
        ]);
        handle_agent_command(
            "127.0.0.1",
            port,
            AgentCommands::Result {
                task_id: "wt1".into(),
                run: "r1".into(),
                offset: 0,
                limit: None,
                json: false,
            },
        )
        .unwrap();
        handle_agent_result("127.0.0.1", port, "wt1", "r1", 1, Some(2), true).unwrap();
        assert!(
            handle_agent_result("127.0.0.1", port, "wt1", "missing", 0, None, false)
                .unwrap_err()
                .to_string()
                .contains("404")
        );
        server.join().unwrap();
    }

    #[test]
    fn handle_agent_command_dispatches_all_manager_subcommands() {
        use crate::cli::AgentCommands;
        use crate::commands::agent::handle_agent_command;

        let task_json = json!({
            "taskId": "wt_disp1",
            "name": "Dispatch Worker",
            "status": "completed",
            "providerId": "feishu-main",
            "runnerId": "Codex",
            "adapter": "codex",
            "workerSessionKey": "mgr-worker:feishu-main:wt_disp1",
            "workDir": "/tmp/repo"
        });
        let responses = vec![
            (
                202,
                json!({ "success": true, "task": task_json }).to_string(),
            ),
            (200, json!({ "tasks": [task_json] }).to_string()),
            (200, json!({ "task": task_json, "events": [] }).to_string()),
            (
                200,
                json!({ "taskId": "wt_disp1", "events": [] }).to_string(),
            ),
            (
                202,
                json!({ "success": true, "delivery": "started" }).to_string(),
            ),
            (
                200,
                json!({ "success": true, "delivery": "steered" }).to_string(),
            ),
            (200, json!({ "success": true, "aborted": true }).to_string()),
            (
                202,
                json!({ "success": true, "delivery": "retried" }).to_string(),
            ),
            (
                200,
                json!({ "success": true, "worktreeRemoved": false }).to_string(),
            ),
            (
                200,
                json!({ "success": true, "archivedCount": 1, "worktreesRemoved": 0 }).to_string(),
            ),
            (
                200,
                json!({ "success": true, "worktreeRemoved": false }).to_string(),
            ),
            (200, json!({ "task": task_json, "events": [] }).to_string()),
            (200, json!({ "success": true }).to_string()),
            (
                200,
                json!({ "success": true, "choice": "Yes", "delivery": "started" }).to_string(),
            ),
            (200, json!({ "sessions": [] }).to_string()),
            (
                201,
                json!({ "success": true, "task": task_json }).to_string(),
            ),
            (200, json!({ "devices": [] }).to_string()),
            (200, json!({ "workspaces": [] }).to_string()),
        ];
        let (port, handle) = spawn_mock_manager_http_server(responses);

        for cmd in [
            AgentCommands::Spawn(Box::new(crate::cli::AgentSpawnCliArgs {
                prompt: "p".into(),
                name: Some("n".into()),
                runner: Some("Codex".into()),
                model: Some("gpt-5.4".into()),
                effort: Some("high".into()),
                cwd: None,
                worktree: false,
                branch: None,
                device: None,
                provider: Some("feishu-main".into()),
                parent_session: None,
                receive_id_type: None,
                receive_id: None,
                reply_to: None,
                reply_in_thread: false,
                thread_id: None,
                silent: true,
                no_notify: true,
                timeout_secs: Some(30),
                json: true,
            })),
            AgentCommands::List {
                provider: None,
                parent_session: None,
                status: None,
                runner: None,
                search: None,
                include_archived: false,
                limit: None,
                offset: None,
                view: None,
                full: false,
                status_only: false,
                json: true,
            },
            AgentCommands::Status {
                task_id: "wt_disp1".into(),
                json: true,
            },
            AgentCommands::Logs {
                task_id: "wt_disp1".into(),
                limit: 10,
                json: true,
            },
            AgentCommands::Send(Box::new(crate::cli::AgentSendCliArgs {
                task_id: "wt_disp1".into(),
                message: "next".into(),
                mode: "steer".into(),
                queue: false,
                model: Some("claude-sonnet-4-6".into()),
                effort: Some("medium".into()),
                timeout_secs: None,
                json: true,
            })),
            AgentCommands::Guide {
                message: "steer".into(),
                session: None,
                task: Some("wt_disp1".into()),
                json: true,
            },
            AgentCommands::Stop {
                task_id: "wt_disp1".into(),
                json: true,
            },
            AgentCommands::Retry {
                task_id: "wt_disp1".into(),
                prompt: None,
                model: None,
                effort: None,
                timeout_secs: None,
                json: true,
            },
            AgentCommands::Archive {
                task_id: Some("wt_disp1".into()),
                all_finished: false,
                provider: None,
                cleanup_worktree: false,
                json: true,
            },
            AgentCommands::Archive {
                task_id: None,
                all_finished: true,
                provider: Some("feishu-main".into()),
                cleanup_worktree: false,
                json: true,
            },
            AgentCommands::Delete {
                task_id: "wt_disp1".into(),
                force: false,
                cleanup_worktree: false,
                json: true,
            },
            AgentCommands::Wait {
                task_id: "wt_disp1".into(),
                timeout_secs: 5,
                json: true,
            },
            AgentCommands::Ask {
                task_id: "wt_disp1".into(),
                question: "ok?".into(),
                options: vec!["Yes".into()],
                json: true,
            },
            AgentCommands::Answer {
                task_id: "wt_disp1".into(),
                option_index: Some(0),
                answer: None,
                json: true,
            },
            AgentCommands::Sessions {
                action: None,
                adapter: None,
                workspace: None,
                provider: None,
                requester_session: None,
                exclude: None,
                limit: 10,
                json: true,
            },
            AgentCommands::Adopt(Box::new(crate::cli::AgentAdoptCliArgs {
                external_session_id: "ext1".into(),
                adapter: "codex".into(),
                runner: None,
                cwd: None,
                name: None,
                provider: None,
                parent_session: None,
                json: true,
            })),
            AgentCommands::Devices { json: true },
            AgentCommands::Workspaces {
                provider: None,
                json: true,
            },
        ] {
            handle_agent_command("127.0.0.1", port, cmd).expect("dispatch command");
        }

        handle.join().unwrap();
    }

    #[test]
    fn followups_cli_parsing_normalization_and_http_round_trips() {
        use crate::cli::{AgentCommands, AgentFollowupsCommands, Cli, Commands};
        use crate::commands::agent::handle_agent_command;
        use clap::Parser;

        // 1. Positional + --item + --ttl-secs + --json parsing
        let cli = Cli::try_parse_from([
            "bifrost",
            "agent",
            "followups",
            "set",
            "--provider",
            "feishu-main",
            "--session",
            "feishu-main:ou_owner",
            "--item",
            "问题1",
            "问题2",
            "问题3",
            "--ttl-secs",
            "180",
            "--json",
        ])
        .expect("parse followups set");
        let Commands::Agent {
            action:
                AgentCommands::Followups {
                    action:
                        AgentFollowupsCommands::Set {
                            provider,
                            session,
                            items,
                            suggestions,
                            ttl_secs,
                            json,
                        },
                },
        } = cli.command.expect("command")
        else {
            panic!("expected AgentCommands::Followups::Set");
        };
        assert_eq!(provider, "feishu-main");
        assert_eq!(session, "feishu-main:ou_owner");
        assert_eq!(items, vec!["问题1"]);
        assert_eq!(suggestions, vec!["问题2", "问题3"]);
        assert_eq!(ttl_secs, Some(180));
        assert!(json);

        // 2. Recommend parsing
        let cli = Cli::try_parse_from([
            "bifrost",
            "agent",
            "followups",
            "recommend",
            "--provider",
            "feishu-main",
            "--session",
            "feishu-main:ou_owner",
            "--limit",
            "5",
            "--json",
        ])
        .expect("parse followups recommend");
        let Commands::Agent {
            action:
                AgentCommands::Followups {
                    action:
                        AgentFollowupsCommands::Recommend {
                            provider,
                            session,
                            limit,
                            json,
                        },
                },
        } = cli.command.expect("command")
        else {
            panic!("expected AgentCommands::Followups::Recommend");
        };
        assert_eq!(provider, "feishu-main");
        assert_eq!(session.as_deref(), Some("feishu-main:ou_owner"));
        assert_eq!(limit, Some(5));
        assert!(json);

        // 3. Deduplication & max-3 normalization helper
        assert_eq!(
            collect_followup_suggestions(
                &["  Q1\n ".into(), "".into()],
                &["Q1".into(), "Q2".into(), "Q3".into(), "Q4".into()]
            ),
            vec!["Q1", "Q2", "Q3"]
        );

        // 4. Client-side empty validation errors
        assert!(handle_agent_followups_set(
            "127.0.0.1",
            1,
            "",
            "s",
            &["Q1".into()],
            &[],
            None,
            false
        )
        .is_err());
        assert!(handle_agent_followups_set(
            "127.0.0.1",
            1,
            "p",
            " ",
            &["Q1".into()],
            &[],
            None,
            false
        )
        .is_err());
        assert!(handle_agent_followups_set(
            "127.0.0.1",
            1,
            "p",
            "s",
            &["  ".into()],
            &[],
            None,
            false
        )
        .is_err());
        assert!(handle_agent_followups_recommend("127.0.0.1", 1, " ", None, None, false).is_err());

        // 5. Mock HTTP round-trips (human + json + AgentCommands::Followups dispatch)
        let set_resp = json!({
            "ok": true,
            "providerId": "feishu-main",
            "sessionKey": "feishu-main:ou_owner",
            "suggestions": ["查看进展", "分析日志", "继续优化"],
            "ttlSecs": 180,
            "createdAt": 1000,
            "expiresAt": 181000
        })
        .to_string();
        let rec_resp = json!({
            "providerId": "feishu-main",
            "sessionKey": "feishu-main:ou_owner",
            "recentTasks": [],
            "taskCounts": { "needsInput": 0, "running": 1, "failed": 0, "completed": 0 },
            "activeSchedules": [],
            "suggestedFollowUps": ["查看「构建」的最新进展", "停止「构建」", "查看当前工作区与运行状态"]
        })
        .to_string();
        let (port, handle) = spawn_mock_manager_http_server(vec![
            (200, set_resp.clone()),
            (200, set_resp),
            (200, rec_resp.clone()),
            (200, rec_resp),
        ]);
        handle_agent_followups_set(
            "127.0.0.1",
            port,
            "feishu-main",
            "feishu-main:ou_owner",
            &["查看进展".into()],
            &["分析日志".into(), "继续优化".into()],
            Some(180),
            false,
        )
        .unwrap();
        handle_agent_command(
            "127.0.0.1",
            port,
            AgentCommands::Followups {
                action: AgentFollowupsCommands::Set {
                    provider: "feishu-main".into(),
                    session: "feishu-main:ou_owner".into(),
                    items: vec![],
                    suggestions: vec!["查看进展".into()],
                    ttl_secs: None,
                    json: true,
                },
            },
        )
        .unwrap();
        handle_agent_followups_recommend(
            "127.0.0.1",
            port,
            "feishu-main",
            Some("feishu-main:ou_owner".into()),
            Some(5),
            false,
        )
        .unwrap();
        handle_agent_command(
            "127.0.0.1",
            port,
            AgentCommands::Followups {
                action: AgentFollowupsCommands::Recommend {
                    provider: "feishu-main".into(),
                    session: None,
                    limit: None,
                    json: true,
                },
            },
        )
        .unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn agent_list_cli_parse_and_view_conflict_rules() {
        use clap::Parser;

        let parsed = crate::cli::Cli::try_parse_from([
            "bifrost",
            "agent",
            "list",
            "--provider",
            "feishu-main",
            "--status",
            "active",
            "--runner",
            "Codex",
            "--search",
            "feat/list",
            "--limit",
            "10",
            "--offset",
            "5",
            "--status-only",
            "--json",
        ])
        .expect("parse valid agent list flags");

        let Some(crate::cli::Commands::Agent {
            action:
                crate::cli::AgentCommands::List {
                    provider,
                    status,
                    runner,
                    search,
                    limit,
                    offset,
                    view,
                    full,
                    status_only,
                    json,
                    ..
                },
        }) = parsed.command
        else {
            panic!("expected AgentCommands::List");
        };
        assert_eq!(provider.as_deref(), Some("feishu-main"));
        assert_eq!(status.as_deref(), Some("active"));
        assert_eq!(runner.as_deref(), Some("Codex"));
        assert_eq!(search.as_deref(), Some("feat/list"));
        assert_eq!(limit, Some(10));
        assert_eq!(offset, Some(5));
        assert_eq!(view, None);
        assert!(!full);
        assert!(status_only);
        assert!(json);

        // Mutually exclusive combinations must be rejected by clap
        assert!(crate::cli::Cli::try_parse_from([
            "bifrost",
            "agent",
            "list",
            "--full",
            "--status-only",
        ])
        .is_err());
        assert!(crate::cli::Cli::try_parse_from([
            "bifrost", "agent", "list", "--full", "--view", "compact",
        ])
        .is_err());
        assert!(crate::cli::Cli::try_parse_from(
            ["bifrost", "agent", "list", "--view", "invalid",]
        )
        .is_err());
    }

    #[test]
    fn agent_list_path_builder_and_text_renderer() {
        let (default_path, default_view) =
            build_agent_list_path(&AgentListArgs::default()).unwrap();
        assert_eq!(default_view, "compact");
        assert_eq!(default_path, "/tasks?view=compact");

        let (full_path, full_view) = build_agent_list_path(&AgentListArgs {
            provider: Some("feishu-main".to_string()),
            status: Some("running,needs_input".to_string()),
            runner: Some("codex".to_string()),
            search: Some("飞书 任务".to_string()),
            include_archived: true,
            limit: Some(15),
            offset: Some(30),
            full: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(full_view, "full");
        assert!(full_path.contains("view=full"));
        assert!(full_path.contains("provider_id=feishu-main"));
        assert!(full_path.contains("status=running%2Cneeds_input"));
        assert!(full_path.contains("runner=codex"));
        assert!(full_path.contains("search=%E9%A3%9E%E4%B9%A6%20%E4%BB%BB%E5%8A%A1"));
        assert!(full_path.contains("include_archived=true"));
        assert!(full_path.contains("limit=15"));
        assert!(full_path.contains("offset=30"));

        let (status_path, status_view) = build_agent_list_path(&AgentListArgs {
            status_only: true,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(status_view, "status");
        assert_eq!(status_path, "/tasks?view=status");

        let (explicit_view_path, explicit_view) = build_agent_list_path(&AgentListArgs {
            view: Some("status".to_string()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(explicit_view, "status");
        assert_eq!(explicit_view_path, "/tasks?view=status");

        // Programmatic conflict guards
        assert!(build_agent_list_path(&AgentListArgs {
            full: true,
            status_only: true,
            ..Default::default()
        })
        .is_err());
        assert!(build_agent_list_path(&AgentListArgs {
            full: true,
            view: Some("compact".to_string()),
            ..Default::default()
        })
        .is_err());
        assert!(build_agent_list_path(&AgentListArgs {
            view: Some("bogus".to_string()),
            ..Default::default()
        })
        .is_err());

        // Render compact, status, full, and empty-offset outputs
        let sample_payload = json!({
            "view": "compact",
            "total": 5,
            "returned": 2,
            "offset": 0,
            "limit": 2,
            "hasMore": true,
            "countsByStatus": { "completed": 4, "running": 1 },
            "tasks": [
                {
                    "taskId": "wt_1",
                    "status": "running",
                    "providerId": "feishu-main",
                    "runnerId": "Codex",
                    "name": "Fix resume",
                    "worktreeBranch": "feat/resume",
                    "prompt": "Full prompt text",
                    "summary": "Full summary text"
                },
                {
                    "taskId": "wt_2",
                    "status": "completed",
                    "providerId": "feishu-main",
                    "runnerId": "Claude",
                    "name": "Slim list",
                    "deviceName": "sg-node"
                }
            ]
        });

        let compact_text = format_agent_list_text(&sample_payload, "compact");
        assert!(compact_text.contains("wt_1"));
        assert!(compact_text.contains("[branch:feat/resume]"));
        assert!(compact_text.contains("[device:sg-node]"));
        assert!(compact_text.contains("Showing 1-2 of 5 tasks (completed=4, running=1)"));
        assert!(compact_text.contains("--offset 2 --limit 2"));
        assert!(!compact_text.contains("Full prompt text"));

        let full_text = format_agent_list_text(&sample_payload, "full");
        assert!(full_text.contains("prompt: Full prompt text"));
        assert!(full_text.contains("summary: Full summary text"));

        let status_text = format_agent_list_text(&sample_payload, "status");
        assert!(status_text.contains("Summary: total=5 (completed=4, running=1)"));
        assert!(status_text.contains("wt_1"));
        assert!(!status_text.contains("PROVIDER"));

        let out_of_range = json!({
            "total": 5,
            "returned": 0,
            "offset": 10,
            "limit": 2,
            "hasMore": false,
            "countsByStatus": { "completed": 5 },
            "tasks": []
        });
        assert!(format_agent_list_text(&out_of_range, "compact")
            .contains("No managed worker tasks on this page (offset=10, total=5)."));
        assert!(format_agent_list_text(&out_of_range, "status")
            .contains("No managed worker tasks on this page (offset=10, total=5)."));

        let empty_payload = json!({
            "total": 0,
            "returned": 0,
            "offset": 0,
            "hasMore": false,
            "countsByStatus": {},
            "tasks": []
        });
        assert!(format_agent_list_text(&empty_payload, "status").contains("Summary: total=0"));
        assert!(format_agent_list_text(&empty_payload, "status")
            .contains("No managed worker tasks found."));
        assert_eq!(
            format_agent_list_text(&empty_payload, "compact"),
            "No managed worker tasks found."
        );

        let more_no_limit = json!({
            "total": 3,
            "returned": 1,
            "offset": 0,
            "hasMore": true,
            "countsByStatus": { "running": 3 },
            "tasks": [{
                "taskId": "wt_9",
                "status": "running",
                "providerId": "feishu-main",
                "runnerId": "Codex",
                "name": "One"
            }]
        });
        assert!(format_agent_list_text(&more_no_limit, "compact").contains("next page: --offset 1"));
    }

    #[test]
    fn agent_list_http_sends_compact_view_by_default_and_supports_overrides() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind capture server");
        let port = listener.local_addr().unwrap().port();
        let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let captured_srv = std::sync::Arc::clone(&captured);

        let handle = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("").to_string();
                captured_srv.lock().unwrap().push(first_line);
                let body = json!({
                    "view": "compact",
                    "total": 0,
                    "returned": 0,
                    "offset": 0,
                    "limit": null,
                    "hasMore": false,
                    "countsByStatus": {},
                    "tasks": []
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        handle_agent_list("127.0.0.1", port, AgentListArgs::default()).unwrap();
        handle_agent_list(
            "127.0.0.1",
            port,
            AgentListArgs {
                status: Some("active".to_string()),
                status_only: true,
                raw_json: true,
                ..Default::default()
            },
        )
        .unwrap();
        handle_agent_list(
            "127.0.0.1",
            port,
            AgentListArgs {
                full: true,
                limit: Some(5),
                offset: Some(10),
                raw_json: true,
                ..Default::default()
            },
        )
        .unwrap();

        handle.join().unwrap();
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].contains("/manager/tasks?view=compact "));
        assert!(reqs[1].contains("/manager/tasks?view=status&status=active "));
        assert!(reqs[2].contains("/manager/tasks?view=full&limit=5&offset=10 "));
    }
}
