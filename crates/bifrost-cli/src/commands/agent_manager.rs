use std::path::PathBuf;

use colored::Colorize;
use serde_json::{json, Value};

use bifrost_core::{BifrostError, Result};

const MANAGER_API_PREFIX: &str = "/_bifrost/api/im-gateway/manager";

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

fn manager_url(host: &str, port: u16, path: &str) -> String {
    format!("http://{host}:{port}{MANAGER_API_PREFIX}{path}")
}

fn parse_ureq_response(
    result: std::result::Result<ureq::Response, ureq::Error>,
    context: &str,
) -> Result<Value> {
    match result {
        Ok(resp) => resp
            .into_json()
            .map_err(|e| BifrostError::Parse(format!("{context}: parse response JSON: {e}"))),
        Err(ureq::Error::Status(code, resp)) => {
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

fn http_get_json(url: &str, context: &str) -> Result<Value> {
    let res = bifrost_core::direct_ureq_agent().get(url).call();
    parse_ureq_response(res, context)
}

fn http_post_json(url: &str, body: &Value, context: &str) -> Result<Value> {
    let res = bifrost_core::direct_ureq_agent().post(url).send_json(body);
    parse_ureq_response(res, context)
}

fn http_delete_json(url: &str, body: &Value, context: &str) -> Result<Value> {
    let res = bifrost_core::direct_ureq_agent()
        .delete(url)
        .send_json(body);
    parse_ureq_response(res, context)
}

fn print_json(value: &Value) {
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
    let payload = build_spawn_payload(&args);
    let url = manager_url(host, port, "/tasks/spawn");
    let value = http_post_json(&url, &payload, "spawn managed worker")?;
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_agent_list(
    host: &str,
    port: u16,
    provider: Option<String>,
    parent_session: Option<String>,
    status: Option<String>,
    include_archived: bool,
    limit: Option<usize>,
    raw_json: bool,
) -> Result<()> {
    let mut query = Vec::new();
    if let Some(p) = provider.as_deref() {
        query.push(format!("provider_id={}", urlencoding::encode(p)));
    }
    if let Some(parent) = parent_session.as_deref() {
        query.push(format!(
            "parent_session_key={}",
            urlencoding::encode(parent)
        ));
    }
    if let Some(st) = status.as_deref() {
        query.push(format!("status={}", urlencoding::encode(st)));
    }
    if include_archived {
        query.push("include_archived=true".to_string());
    }
    if let Some(n) = limit {
        query.push(format!("limit={n}"));
    }
    let suffix = if query.is_empty() {
        "/tasks".to_string()
    } else {
        format!("/tasks?{}", query.join("&"))
    };
    let value = http_get_json(&manager_url(host, port, &suffix), "list managed workers")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }
    let tasks = value["tasks"].as_array().cloned().unwrap_or_default();
    if tasks.is_empty() {
        println!("{}", "No managed worker tasks found.".dimmed());
        return Ok(());
    }
    println!(
        "{:<16} {:<12} {:<14} {:<14} {}",
        "TASK_ID".bold(),
        "STATUS".bold(),
        "PROVIDER".bold(),
        "RUNNER".bold(),
        "NAME / TARGET".bold()
    );
    println!("{}", "─".repeat(80));
    for task in tasks {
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
        println!(
            "{:<16} {:<12} {:<14} {:<14} {}{}",
            task_id, st, pid, runner, name, extra
        );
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
            Some("feishu-main".to_string()),
            Some("feishu-main:ou_1".to_string()),
            Some("running".to_string()),
            true,
            Some(10),
            false,
        )
        .unwrap();
        handle_agent_list("127.0.0.1", port, None, None, None, false, None, false).unwrap();
        handle_agent_list("127.0.0.1", port, None, None, None, false, None, true).unwrap();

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
            AgentCommands::Spawn {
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
            },
            AgentCommands::List {
                provider: None,
                parent_session: None,
                status: None,
                include_archived: false,
                limit: None,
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
            AgentCommands::Send {
                task_id: "wt_disp1".into(),
                message: "next".into(),
                mode: "steer".into(),
                queue: false,
                model: Some("claude-sonnet-4-6".into()),
                effort: Some("medium".into()),
                timeout_secs: None,
                json: true,
            },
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
                adapter: None,
                limit: 10,
                json: true,
            },
            AgentCommands::Adopt {
                external_session_id: "ext1".into(),
                adapter: "codex".into(),
                runner: None,
                cwd: None,
                name: None,
                provider: None,
                parent_session: None,
                json: true,
            },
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
}
