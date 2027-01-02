use bifrost_core::{BifrostError, Result};
use colored::Colorize;
use serde_json::{json, Value};

use crate::cli::AgentMailboxCommands;

use super::agent_manager::{http_get_json, http_post_json, manager_url, print_json};

const ENV_TASK_ID: &str = "BIFROST_MANAGER_TASK_ID";
const ENV_PARENT_SESSION: &str = "BIFROST_PARENT_SESSION";
const ENV_PROVIDER: &str = "BIFROST_MANAGER_PROVIDER";
const ENV_MANAGER_SESSION: &str = "BIFROST_MANAGER_SESSION";
const ENV_MAILBOX_HOP: &str = "BIFROST_MAILBOX_HOP";

pub(crate) struct AgentReportArgs {
    pub message: String,
    pub kind: String,
    pub topic: Option<String>,
    pub silent: bool,
    pub dedupe_key: Option<String>,
    pub task: Option<String>,
    pub parent_session: Option<String>,
    pub provider: Option<String>,
    pub raw_json: bool,
}

fn non_empty_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .as_deref()
        .and_then(|s| non_empty_opt(Some(s)))
}

fn current_hop_count_from_env() -> Option<u32> {
    env_non_empty(ENV_MAILBOX_HOP).and_then(|v| v.parse::<u32>().ok())
}

pub(crate) fn handle_agent_mailbox(
    host: &str,
    port: u16,
    action: AgentMailboxCommands,
) -> Result<()> {
    match action {
        AgentMailboxCommands::Send(args) => {
            let crate::cli::AgentMailboxSendArgs {
                to,
                kind,
                topic,
                mode,
                notify,
                dedupe_key,
                from_session,
                provider,
                message,
                json,
            } = *args;
            let effective_mode = if notify {
                "notify".to_string()
            } else {
                mode.unwrap_or_else(|| "inbox".to_string())
            };
            let from_session = non_empty_opt(from_session.as_deref())
                .or_else(|| env_non_empty(ENV_MANAGER_SESSION))
                .ok_or_else(|| {
                    BifrostError::Config(format!(
                        "--from-session is required (or set {ENV_MANAGER_SESSION})"
                    ))
                })?;
            let provider =
                non_empty_opt(provider.as_deref()).or_else(|| env_non_empty(ENV_PROVIDER));
            let mut body = json!({
                "fromKind": "manager",
                "fromId": from_session,
                "toSessionKey": to.trim(),
                "kind": kind,
                "body": message,
                "deliveryMode": effective_mode,
            });
            if let Some(t) = non_empty_opt(topic.as_deref()) {
                body["topic"] = json!(t);
            }
            if let Some(dk) = non_empty_opt(dedupe_key.as_deref()) {
                body["dedupeKey"] = json!(dk);
            }
            if let Some(p) = provider {
                body["providerId"] = json!(p);
            }
            if let Some(hop) = current_hop_count_from_env() {
                body["hopCount"] = json!(hop);
            }

            let url = manager_url(host, port, "/mailbox/send");
            let value = http_post_json(&url, &body, "send workspace mailbox message")?;
            if json {
                print_json(&value);
                return Ok(());
            }
            print_send_summary(&value);
            Ok(())
        }
        AgentMailboxCommands::List {
            session,
            status,
            limit,
            json,
        } => {
            let session = non_empty_opt(session.as_deref())
                .or_else(|| env_non_empty(ENV_MANAGER_SESSION))
                .ok_or_else(|| {
                    BifrostError::Config(format!(
                        "--session is required (or set {ENV_MANAGER_SESSION})"
                    ))
                })?;
            let query = format!(
                "session_key={}&status={}&limit={}",
                urlencoding::encode(&session),
                urlencoding::encode(&status),
                limit.clamp(1, 100)
            );
            let url = manager_url(host, port, &format!("/mailbox?{query}"));
            let value = http_get_json(&url, "list workspace mailbox messages")?;
            if json {
                print_json(&value);
                return Ok(());
            }
            print_list_summary(&value);
            Ok(())
        }
        AgentMailboxCommands::Read {
            mail_id,
            session,
            no_mark_read,
            json,
        } => {
            if matches!(mail_id.trim(), "" | "." | "..") {
                return Err(BifrostError::Config("invalid mailbox id".into()));
            }
            let encoded_id = urlencoding::encode(mail_id.trim());
            let mut params = Vec::new();
            if let Some(sk) =
                non_empty_opt(session.as_deref()).or_else(|| env_non_empty(ENV_MANAGER_SESSION))
            {
                params.push(format!("session_key={}", urlencoding::encode(&sk)));
            }
            if no_mark_read {
                params.push("mark_read=false".to_string());
            }
            let suffix = if params.is_empty() {
                format!("/mailbox/{encoded_id}")
            } else {
                format!("/mailbox/{encoded_id}?{}", params.join("&"))
            };
            let url = manager_url(host, port, &suffix);
            let value = http_get_json(&url, "read workspace mailbox message")?;
            if json {
                print_json(&value);
                return Ok(());
            }
            print_read_summary(&value);
            Ok(())
        }
        AgentMailboxCommands::Ack {
            mail_ids,
            session,
            json,
        } => {
            let mut body = json!({
                "mailIds": mail_ids,
            });
            if let Some(sk) =
                non_empty_opt(session.as_deref()).or_else(|| env_non_empty(ENV_MANAGER_SESSION))
            {
                body["sessionKey"] = json!(sk);
            }
            let url = manager_url(host, port, "/mailbox/ack");
            let value = http_post_json(&url, &body, "acknowledge workspace mailbox messages")?;
            if json {
                print_json(&value);
                return Ok(());
            }
            let count = value["ackedCount"].as_u64().unwrap_or(0);
            println!(
                "{} Acknowledged {} mailbox message(s)",
                "✓".bright_green(),
                count
            );
            Ok(())
        }
    }
}

pub(crate) fn handle_agent_report(host: &str, port: u16, args: AgentReportArgs) -> Result<()> {
    let task_id = non_empty_opt(args.task.as_deref())
        .or_else(|| env_non_empty(ENV_TASK_ID))
        .ok_or_else(|| {
            BifrostError::Config(format!(
                "--task is required outside a managed Worker environment (missing {ENV_TASK_ID})"
            ))
        })?;
    let parent_session =
        non_empty_opt(args.parent_session.as_deref()).or_else(|| env_non_empty(ENV_PARENT_SESSION));
    let provider = non_empty_opt(args.provider.as_deref()).or_else(|| env_non_empty(ENV_PROVIDER));

    let delivery_mode = if args.silent { "inbox" } else { "notify" };
    let mut body = json!({
        "fromKind": "worker",
        "fromTaskId": task_id,
        "kind": args.kind,
        "body": args.message,
        "deliveryMode": delivery_mode,
        "silent": args.silent,
    });
    if let Some(to) = parent_session {
        body["toSessionKey"] = json!(to);
    }
    if let Some(p) = provider {
        body["providerId"] = json!(p);
    }
    if let Some(t) = non_empty_opt(args.topic.as_deref()) {
        body["topic"] = json!(t);
    }
    if let Some(dk) = non_empty_opt(args.dedupe_key.as_deref()) {
        body["dedupeKey"] = json!(dk);
    }

    let url = manager_url(host, port, "/mailbox/send");
    if super::agent_report_relay::forward(&body)? {
        if args.raw_json {
            print_json(&json!({"forwarded":true,"receipt":"remote_stream"}));
        } else {
            println!("Forwarded to parent stream. Mailbox receipt pending.");
        }
        return Ok(());
    }
    let value = http_post_json(&url, &body, "report worker progress to parent manager")?;
    if args.raw_json {
        print_json(&value);
        return Ok(());
    }
    print_send_summary(&value);
    Ok(())
}

fn print_send_summary(value: &Value) {
    let msg = &value["message"];
    let mail_id = msg["mailId"].as_str().unwrap_or("-");
    let to = msg["toSessionKey"].as_str().unwrap_or("-");
    let mode = msg["deliveryMode"].as_str().unwrap_or("-");
    let woke = value["woke"].as_bool().unwrap_or(false);
    let dedup = value["deduplicated"].as_bool().unwrap_or(false);
    let rate_limited = value["rateLimited"].as_bool().unwrap_or(false);
    let downgraded = value["downgradedToInbox"].as_bool().unwrap_or(false);

    let mut notes = Vec::new();
    if woke {
        notes.push("woke=true");
    }
    if dedup {
        notes.push("deduplicated");
    }
    if rate_limited {
        notes.push("rate_limited->inbox");
    }
    if downgraded {
        notes.push("hop_limit->inbox");
    }
    let suffix = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join(", "))
    };
    println!(
        "{} Mailbox {} -> {} [{}]{}",
        "✓".bright_green(),
        mail_id.bright_cyan().bold(),
        to,
        mode,
        suffix
    );
}

fn print_list_summary(value: &Value) {
    let session = value["sessionKey"].as_str().unwrap_or("-");
    let messages = value["messages"].as_array().cloned().unwrap_or_default();
    if messages.is_empty() {
        println!(
            "{}",
            format!("No mailbox messages found for {session}.").dimmed()
        );
        return;
    }
    println!(
        "{:<18} {:<10} {:<10} {:<26} {}",
        "MAIL_ID".bold(),
        "STATUS".bold(),
        "KIND".bold(),
        "FROM".bold(),
        "TOPIC / PREVIEW".bold()
    );
    println!("{}", "─".repeat(96));
    for m in messages {
        let from = format!(
            "{}:{}",
            m["fromKind"].as_str().unwrap_or("-"),
            m["fromId"].as_str().unwrap_or("-")
        );
        let preview = match m["topic"].as_str().filter(|s| !s.trim().is_empty()) {
            Some(t) => format!("[{t}] {}", m["body"].as_str().unwrap_or("")),
            None => m["body"].as_str().unwrap_or("").to_string(),
        };
        let snippet: String = preview.chars().take(60).collect();
        println!(
            "{:<18} {:<10} {:<10} {:<26} {}",
            m["mailId"].as_str().unwrap_or("-"),
            m["status"].as_str().unwrap_or("-"),
            m["kind"].as_str().unwrap_or("-"),
            from,
            snippet
        );
    }
}

fn print_read_summary(value: &Value) {
    let m = &value["message"];
    println!(
        "Mail {} [{} · {}]",
        m["mailId"].as_str().unwrap_or("-").bright_cyan().bold(),
        m["kind"].as_str().unwrap_or("-"),
        m["status"].as_str().unwrap_or("-"),
    );
    println!(
        "From: {}:{} -> To: {}",
        m["fromKind"].as_str().unwrap_or("-"),
        m["fromId"].as_str().unwrap_or("-"),
        m["toSessionKey"].as_str().unwrap_or("-")
    );
    if let Some(topic) = m["topic"].as_str().filter(|s| !s.trim().is_empty()) {
        println!("Topic: {}", topic.bold());
    }
    println!("\n{}", m["body"].as_str().unwrap_or(""));
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use std::thread;

    use clap::{CommandFactory, Parser};
    use serde_json::json;

    use crate::cli::{
        AgentCommands, AgentMailboxCommands, AgentMailboxSendArgs, AgentReportCliArgs, Cli,
        Commands,
    };
    use crate::commands::agent::handle_agent_command;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn cli_command_fits_inside_2mib_linux_default_test_stack() {
        let handle = std::thread::Builder::new()
            .name("cli-2mib-stack-check".to_string())
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let mut cmd = Cli::command();
                let err = cmd
                    .try_get_matches_from_mut(["bifrost", "agent", "mailbox", "--help"])
                    .expect_err("--help renders help");
                let rendered = err.render().to_string();
                assert!(rendered.contains("send"));
                assert!(rendered.contains("list"));
                assert!(rendered.contains("read"));
                assert!(rendered.contains("ack"));
            })
            .expect("spawn 2MiB stack thread");
        handle.join().expect("Cli::command must fit in 2 MiB stack");
    }

    #[test]
    fn mailbox_and_report_cli_parse_subcommands() {
        crate::run_with_large_stack(|| {
            let send_cli = Cli::try_parse_from([
                "bifrost",
                "agent",
                "mailbox",
                "send",
                "--to",
                "weixin:ou_owner",
                "--kind",
                "handoff",
                "--topic",
                "PR Ready",
                "--notify",
                "--dedupe-key",
                "pr-42",
                "--from-session",
                "feishu-main:ou_owner",
                "--provider",
                "feishu-main",
                "CI is green",
                "--json",
            ])
            .expect("parse mailbox send");
            match send_cli.command {
                Some(Commands::Agent {
                    action: AgentCommands::Mailbox { action },
                }) => match *action {
                    AgentMailboxCommands::Send(args) => {
                        assert_eq!(args.to, "weixin:ou_owner");
                        assert_eq!(args.kind, "handoff");
                        assert_eq!(args.topic.as_deref(), Some("PR Ready"));
                        assert!(args.notify);
                        assert_eq!(args.dedupe_key.as_deref(), Some("pr-42"));
                        assert_eq!(args.from_session.as_deref(), Some("feishu-main:ou_owner"));
                        assert_eq!(args.provider.as_deref(), Some("feishu-main"));
                        assert_eq!(args.message, "CI is green");
                        assert!(args.json);
                    }
                    _ => panic!("unexpected parsed mailbox action"),
                },
                _ => panic!("unexpected parsed command"),
            }

            let list_cli = Cli::try_parse_from([
                "bifrost",
                "agent",
                "mailbox",
                "list",
                "--session",
                "feishu-main:ou_owner",
                "--status",
                "all",
                "--limit",
                "10",
                "--json",
            ])
            .expect("parse mailbox list");
            match list_cli.command {
                Some(Commands::Agent {
                    action: AgentCommands::Mailbox { action },
                }) => assert!(matches!(
                    *action,
                    AgentMailboxCommands::List {
                        limit: 10,
                        json: true,
                        ..
                    }
                )),
                _ => panic!("unexpected parsed list command"),
            }

            let read_cli = Cli::try_parse_from([
                "bifrost",
                "agent",
                "mailbox",
                "read",
                "mail_abc123",
                "--session",
                "feishu-main:ou_owner",
                "--no-mark-read",
                "--json",
            ])
            .expect("parse mailbox read");
            match read_cli.command {
                Some(Commands::Agent {
                    action: AgentCommands::Mailbox { action },
                }) => assert!(matches!(
                    *action,
                    AgentMailboxCommands::Read {
                        no_mark_read: true,
                        json: true,
                        ..
                    }
                )),
                _ => panic!("unexpected parsed read command"),
            }

            let ack_cli = Cli::try_parse_from([
                "bifrost",
                "agent",
                "mailbox",
                "ack",
                "mail_1",
                "mail_2",
                "--session",
                "feishu-main:ou_owner",
                "--json",
            ])
            .expect("parse mailbox ack");
            match ack_cli.command {
                Some(Commands::Agent {
                    action: AgentCommands::Mailbox { action },
                }) => match *action {
                    AgentMailboxCommands::Ack { mail_ids, json, .. } => {
                        assert_eq!(mail_ids, vec!["mail_1", "mail_2"]);
                        assert!(json);
                    }
                    _ => panic!("unexpected parsed ack action"),
                },
                _ => panic!("unexpected parsed ack command"),
            }

            let report_cli = Cli::try_parse_from([
                "bifrost",
                "agent",
                "report",
                "Root cause isolated",
                "--kind",
                "alert",
                "--topic",
                "Lock bug",
                "--silent",
                "--dedupe-key",
                "rc-1",
                "--task",
                "wt_42",
                "--json",
            ])
            .expect("parse agent report");
            match report_cli.command {
                Some(Commands::Agent {
                    action: AgentCommands::Report(args),
                }) => {
                    assert_eq!(args.message, "Root cause isolated");
                    assert_eq!(args.kind, "alert");
                    assert_eq!(args.topic.as_deref(), Some("Lock bug"));
                    assert!(args.silent);
                    assert_eq!(args.dedupe_key.as_deref(), Some("rc-1"));
                    assert_eq!(args.task.as_deref(), Some("wt_42"));
                    assert!(args.json);
                }
                _ => panic!("unexpected parsed report command"),
            }
        });
    }

    #[test]
    fn mailbox_and_report_cli_http_round_trips() {
        crate::run_with_large_stack(|| {
            let _guard = ENV_LOCK.lock().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
            let port = listener.local_addr().unwrap().port();

            let server = thread::spawn(move || {
                let mut seen = Vec::new();
                for _ in 0..11 {
                    let (mut stream, _) = listener.accept().expect("accept");
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let header_end = loop {
                        let n = stream.read(&mut chunk).unwrap_or(0);
                        if n == 0 {
                            break raw.len();
                        }
                        raw.extend_from_slice(&chunk[..n]);
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                    };
                    let header_str = String::from_utf8_lossy(&raw[..header_end]).to_string();
                    let content_length = header_str
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    while raw.len() < header_end + content_length {
                        let n = stream.read(&mut chunk).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                    }
                    let first_line = header_str.lines().next().unwrap_or("").to_string();
                    let body = String::from_utf8_lossy(&raw[header_end..]).to_string();
                    seen.push((first_line.clone(), body));

                    let resp_body = if first_line
                        .contains("POST /_bifrost/api/im-gateway/manager/mailbox/send")
                    {
                        if seen.len() == 1 {
                            json!({
                                "success": true,
                                "woke": true,
                                "deduplicated": false,
                                "rateLimited": false,
                                "downgradedToInbox": false,
                                "message": {
                                    "mailId": "mail_test001",
                                    "toSessionKey": "feishu-main:ou_owner",
                                    "deliveryMode": "notify",
                                    "kind": "progress",
                                    "status": "unread",
                                    "fromKind": "worker",
                                    "fromId": "wt_env_1",
                                    "body": "done"
                                }
                            })
                        } else {
                            json!({
                                "success": true,
                                "woke": false,
                                "deduplicated": true,
                                "rateLimited": true,
                                "downgradedToInbox": true,
                                "message": {
                                    "mailId": "mail_test002",
                                    "toSessionKey": "weixin:ou_owner",
                                    "deliveryMode": "inbox",
                                    "kind": "note",
                                    "status": "unread",
                                    "fromKind": "manager",
                                    "fromId": "feishu-main:ou_owner",
                                    "body": "FYI"
                                }
                            })
                        }
                    } else if first_line.contains("GET /_bifrost/api/im-gateway/manager/mailbox?") {
                        if first_line.contains("status=acked") {
                            json!({
                                "sessionKey": "feishu-main:ou_owner",
                                "status": "acked",
                                "messages": []
                            })
                        } else {
                            json!({
                                "sessionKey": "feishu-main:ou_owner",
                                "status": "unread",
                                "messages": [{
                                    "mailId": "mail_test001",
                                    "status": "unread",
                                    "kind": "progress",
                                    "fromKind": "worker",
                                    "fromId": "wt_env_1",
                                    "topic": "Step 1",
                                    "body": "done"
                                }, {
                                    "mailId": "mail_test002",
                                    "status": "unread",
                                    "kind": "note",
                                    "fromKind": "manager",
                                    "fromId": "weixin:ou_owner",
                                    "body": "plain note"
                                }]
                            })
                        }
                    } else if first_line
                        .contains("GET /_bifrost/api/im-gateway/manager/mailbox/mail_test001")
                    {
                        json!({
                            "message": {
                                "mailId": "mail_test001",
                                "status": "read",
                                "kind": "progress",
                                "fromKind": "worker",
                                "fromId": "wt_env_1",
                                "toSessionKey": "feishu-main:ou_owner",
                                "topic": "Step 1",
                                "body": "full body"
                            }
                        })
                    } else {
                        json!({
                            "success": true,
                            "ackedCount": 1,
                            "messages": []
                        })
                    };
                    let json_str = resp_body.to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        json_str.len(),
                        json_str
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                seen
            });

            // 1. Report reading Worker runtime env vars automatically
            std::env::set_var("BIFROST_MANAGER_TASK_ID", "wt_env_1");
            std::env::set_var("BIFROST_PARENT_SESSION", "feishu-main:ou_owner");
            std::env::set_var("BIFROST_MANAGER_PROVIDER", "feishu-main");
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Report(Box::new(AgentReportCliArgs {
                    message: "Milestone reached".to_string(),
                    kind: "progress".to_string(),
                    topic: Some("Step 1".to_string()),
                    silent: false,
                    dedupe_key: Some("ms-1".to_string()),
                    task: None,
                    parent_session: None,
                    provider: None,
                    json: false,
                })),
            )
            .expect("agent report");

            // 2. Mailbox send forwarding BIFROST_MAILBOX_HOP (human output with all notes)
            std::env::set_var("BIFROST_MANAGER_SESSION", "feishu-main:ou_owner");
            std::env::set_var("BIFROST_MAILBOX_HOP", "1");
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::Send(Box::new(AgentMailboxSendArgs {
                        to: "weixin:ou_owner".to_string(),
                        kind: "note".to_string(),
                        topic: Some("Handoff".to_string()),
                        mode: None,
                        notify: true,
                        dedupe_key: Some("dk-2".to_string()),
                        from_session: None,
                        provider: None,
                        message: "FYI".to_string(),
                        json: false,
                    }))),
                },
            )
            .expect("mailbox send");

            // 3. List non-empty
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::List {
                        session: None,
                        status: "unread".to_string(),
                        limit: 20,
                        json: false,
                    }),
                },
            )
            .expect("mailbox list");

            // 4. List empty
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::List {
                        session: None,
                        status: "acked".to_string(),
                        limit: 20,
                        json: false,
                    }),
                },
            )
            .expect("mailbox list empty");

            // 5. Read with no_mark_read=true & json=true
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::Read {
                        mail_id: "mail_test001".to_string(),
                        session: None,
                        no_mark_read: true,
                        json: true,
                    }),
                },
            )
            .expect("mailbox read json");

            // 6. Read human formatted
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::Read {
                        mail_id: "mail_test001".to_string(),
                        session: None,
                        no_mark_read: false,
                        json: false,
                    }),
                },
            )
            .expect("mailbox read");

            // 7. Ack human formatted
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::Ack {
                        mail_ids: vec!["mail_test001".to_string()],
                        session: None,
                        json: false,
                    }),
                },
            )
            .expect("mailbox ack");

            // 8-11. JSON output paths for report, send, list, ack
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Report(Box::new(AgentReportCliArgs {
                    message: "JSON report".to_string(),
                    kind: "alert".to_string(),
                    topic: None,
                    silent: true,
                    dedupe_key: None,
                    task: None,
                    parent_session: None,
                    provider: None,
                    json: true,
                })),
            )
            .expect("agent report json");
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::Send(Box::new(AgentMailboxSendArgs {
                        to: "weixin:ou_owner".to_string(),
                        kind: "note".to_string(),
                        topic: None,
                        mode: Some("inbox".to_string()),
                        notify: false,
                        dedupe_key: None,
                        from_session: None,
                        provider: None,
                        message: "JSON send".to_string(),
                        json: true,
                    }))),
                },
            )
            .expect("mailbox send json");
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::List {
                        session: None,
                        status: "unread".to_string(),
                        limit: 20,
                        json: true,
                    }),
                },
            )
            .expect("mailbox list json");
            handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::Ack {
                        mail_ids: vec!["mail_test001".to_string()],
                        session: None,
                        json: true,
                    }),
                },
            )
            .expect("mailbox ack json");

            std::env::remove_var("BIFROST_MANAGER_TASK_ID");
            std::env::remove_var("BIFROST_PARENT_SESSION");
            std::env::remove_var("BIFROST_MANAGER_PROVIDER");
            std::env::remove_var("BIFROST_MANAGER_SESSION");
            std::env::remove_var("BIFROST_MAILBOX_HOP");

            // Missing required env / flags fail cleanly before HTTP
            assert!(handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Report(Box::new(AgentReportCliArgs {
                    message: "Missing task".to_string(),
                    kind: "progress".to_string(),
                    topic: None,
                    silent: true,
                    dedupe_key: None,
                    task: None,
                    parent_session: None,
                    provider: None,
                    json: true,
                })),
            )
            .is_err());
            assert!(handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::Send(Box::new(AgentMailboxSendArgs {
                        to: "weixin:ou_owner".to_string(),
                        kind: "note".to_string(),
                        topic: None,
                        mode: Some("inbox".to_string()),
                        notify: false,
                        dedupe_key: None,
                        from_session: None,
                        provider: None,
                        message: "Missing from".to_string(),
                        json: true,
                    }))),
                },
            )
            .is_err());
            assert!(handle_agent_command(
                "127.0.0.1",
                port,
                AgentCommands::Mailbox {
                    action: Box::new(AgentMailboxCommands::List {
                        session: None,
                        status: "unread".to_string(),
                        limit: 20,
                        json: true,
                    }),
                },
            )
            .is_err());

            let seen = server.join().expect("server thread");
            assert_eq!(seen.len(), 11);
            let report_payload: serde_json::Value =
                serde_json::from_str(&seen[0].1).expect("report payload json");
            assert_eq!(report_payload["fromKind"], "worker");
            assert_eq!(report_payload["fromTaskId"], "wt_env_1");
            assert_eq!(report_payload["toSessionKey"], "feishu-main:ou_owner");
            assert_eq!(report_payload["deliveryMode"], "notify");

            let send_payload: serde_json::Value =
                serde_json::from_str(&seen[1].1).expect("send payload json");
            assert_eq!(send_payload["fromKind"], "manager");
            assert_eq!(send_payload["fromId"], "feishu-main:ou_owner");
            assert_eq!(send_payload["deliveryMode"], "notify");
            assert_eq!(send_payload["hopCount"], 1);
            assert!(seen[4].0.contains("mark_read=false"));
        });
    }
}
