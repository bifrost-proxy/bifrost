use std::path::PathBuf;

use bifrost_core::Result;
use colored::Colorize;

use super::agent_manager::{http_get_json, manager_url, print_json};

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_agent_peer_sessions_list(
    host: &str,
    port: u16,
    workspace: Option<PathBuf>,
    provider: Option<String>,
    requester_session: Option<String>,
    exclude: Option<String>,
    limit: usize,
    raw_json: bool,
) -> Result<()> {
    let mut query = vec![format!("limit={}", limit.clamp(1, 50))];
    if let Some(ws) = workspace {
        query.push(format!(
            "workspace={}",
            urlencoding::encode(&ws.display().to_string())
        ));
    }
    if let Some(p) = provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        query.push(format!("provider={}", urlencoding::encode(p)));
    }
    if let Some(req) = requester_session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query.push(format!("requester_session={}", urlencoding::encode(req)));
    }
    if let Some(ex) = exclude.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        query.push(format!("exclude={}", urlencoding::encode(ex)));
    }

    let url = manager_url(host, port, &format!("/peer-sessions?{}", query.join("&")));
    let value = http_get_json(&url, "list workspace peer sessions")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }

    let workspace_dir = value["workspaceDir"].as_str().unwrap_or("-");
    let sessions = value["sessions"].as_array().cloned().unwrap_or_default();
    if sessions.is_empty() {
        println!(
            "{}",
            format!("No peer sessions found in workspace {workspace_dir}.").dimmed()
        );
        return Ok(());
    }

    println!("Workspace: {}", workspace_dir.bold());
    println!(
        "{:<36} {:<16} {:<20} {:<9} {}",
        "SESSION_KEY".bold(),
        "PROVIDER".bold(),
        "SCOPE".bold(),
        "STATUS".bold(),
        "LAST_ACTIVITY".bold()
    );
    println!("{}", "─".repeat(108));
    for item in sessions {
        let provider_label = item["providerId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|pid| format!("{pid}({})", item["providerType"].as_str().unwrap_or("-")))
            .unwrap_or_else(|| item["providerType"].as_str().unwrap_or("-").to_string());
        println!(
            "{:<36} {:<16} {:<20} {:<9} {}",
            item["sessionKey"].as_str().unwrap_or("-"),
            provider_label,
            item["scope"].as_str().unwrap_or("-"),
            item["status"].as_str().unwrap_or("-"),
            item["lastActivity"].as_str().unwrap_or("-"),
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_agent_peer_session_read(
    host: &str,
    port: u16,
    session_key: &str,
    tail: usize,
    max_chars: Option<usize>,
    workspace: Option<PathBuf>,
    provider: Option<String>,
    requester_session: Option<String>,
    raw_json: bool,
) -> Result<()> {
    let encoded_key = urlencoding::encode(session_key.trim());
    let mut query = vec![format!("tail={}", tail.clamp(1, 50))];
    if let Some(mc) = max_chars {
        query.push(format!("max_chars={}", mc.clamp(64, 2_000)));
    }
    if let Some(ws) = workspace {
        query.push(format!(
            "workspace={}",
            urlencoding::encode(&ws.display().to_string())
        ));
    }
    if let Some(p) = provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        query.push(format!("provider={}", urlencoding::encode(p)));
    }
    if let Some(req) = requester_session
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query.push(format!("requester_session={}", urlencoding::encode(req)));
    }

    let url = manager_url(
        host,
        port,
        &format!("/peer-sessions/{encoded_key}/read?{}", query.join("&")),
    );
    let value = http_get_json(&url, "read workspace peer session")?;
    if raw_json {
        print_json(&value);
        return Ok(());
    }

    let session = &value["session"];
    println!(
        "Peer Session: {} ({} · {} · {})",
        session["sessionKey"].as_str().unwrap_or(session_key).bold(),
        session["providerType"].as_str().unwrap_or("-"),
        session["scope"].as_str().unwrap_or("-"),
        session["status"].as_str().unwrap_or("-"),
    );
    let turns = value["turns"].as_array().cloned().unwrap_or_default();
    if turns.is_empty() {
        println!(
            "{}",
            "No recent turns recorded for this peer session.".dimmed()
        );
        return Ok(());
    }
    for turn in turns {
        let role = turn["role"].as_str().unwrap_or("unknown");
        let content = turn["content"].as_str().unwrap_or("");
        println!("[{}] {}", role.bold(), content);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use clap::Parser;
    use serde_json::json;

    use crate::cli::{AgentCommands, AgentSessionsCommands, Cli, Commands};
    use crate::commands::agent::handle_agent_command;

    #[test]
    fn peer_sessions_cli_parses_list_and_read_subcommands() {
        let mgr_ws = std::env::temp_dir().join("bifrost-mgr-ws");
        let mgr_ws_str = mgr_ws.to_string_lossy().to_string();

        let list_cli = Cli::try_parse_from([
            "bifrost",
            "agent",
            "sessions",
            "--workspace",
            &mgr_ws_str,
            "--requester-session",
            "feishu-main:ou_owner",
            "--limit",
            "5",
            "--json",
        ])
        .expect("parse peer sessions list");
        match list_cli.command {
            Some(Commands::Agent {
                action:
                    AgentCommands::Sessions {
                        action: None,
                        workspace,
                        requester_session,
                        limit,
                        json,
                        ..
                    },
            }) => {
                assert_eq!(workspace.unwrap(), mgr_ws);
                assert_eq!(requester_session.as_deref(), Some("feishu-main:ou_owner"));
                assert_eq!(limit, 5);
                assert!(json);
            }
            _ => panic!("unexpected parsed command"),
        }

        let read_cli = Cli::try_parse_from([
            "bifrost",
            "agent",
            "sessions",
            "read",
            "im:feishu-main:group:oc_1:thread:omt_1",
            "--tail",
            "8",
            "--workspace",
            &mgr_ws_str,
            "--requester-session",
            "feishu-main:ou_owner",
            "--json",
        ])
        .expect("parse peer sessions read");
        match read_cli.command {
            Some(Commands::Agent {
                action:
                    AgentCommands::Sessions {
                        action:
                            Some(AgentSessionsCommands::Read {
                                session_key,
                                tail,
                                workspace,
                                requester_session,
                                json,
                                ..
                            }),
                        ..
                    },
            }) => {
                assert_eq!(session_key, "im:feishu-main:group:oc_1:thread:omt_1");
                assert_eq!(tail, 8);
                assert_eq!(workspace.unwrap(), mgr_ws);
                assert_eq!(requester_session.as_deref(), Some("feishu-main:ou_owner"));
                assert!(json);
            }
            _ => panic!("unexpected parsed read command"),
        }
    }

    #[test]
    fn peer_sessions_cli_http_round_trips() {
        let ws_path = std::env::temp_dir().join("bifrost-peer-ws");
        let ws_str = ws_path.display().to_string();
        let ws_encoded = urlencoding::encode(&ws_str).into_owned();
        let ws_str_srv = ws_str.clone();
        let ws_encoded_srv = ws_encoded.clone();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for idx in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body = if idx == 0 {
                    assert!(
                        first_line.contains("/_bifrost/api/im-gateway/manager/peer-sessions?"),
                        "unexpected request line: {first_line}"
                    );
                    assert!(first_line.contains(&format!("workspace={ws_encoded_srv}")));
                    json!({
                        "workspaceDir": ws_str_srv,
                        "sessions": [{
                            "sessionKey": "wx-main:wx_owner",
                            "providerId": "wx-main",
                            "providerType": "weixin",
                            "scope": "direct:wx_owner",
                            "scopeKind": "direct",
                            "workspaceDir": ws_str_srv,
                            "status": "idle",
                            "trustLevel": "owner",
                            "lastActivity": "Hello",
                            "updatedAt": 123
                        }]
                    })
                } else if idx == 1 {
                    assert!(
                        first_line.contains(
                            "/_bifrost/api/im-gateway/manager/peer-sessions/wx-main%3Awx_owner/read?"
                        ),
                        "unexpected read request line: {first_line}"
                    );
                    assert!(first_line.contains("tail=6"));
                    json!({
                        "session": {
                            "sessionKey": "wx-main:wx_owner",
                            "providerId": "wx-main",
                            "providerType": "weixin",
                            "scope": "direct:wx_owner",
                            "scopeKind": "direct",
                            "workspaceDir": ws_str_srv,
                            "status": "idle",
                            "trustLevel": "owner",
                            "updatedAt": 123
                        },
                        "tail": 6,
                        "totalTurns": 2,
                        "turns": [
                            { "role": "user", "content": "Hi", "truncated": false },
                            { "role": "assistant", "content": "Hello", "truncated": false }
                        ]
                    })
                } else if idx == 2 {
                    assert!(first_line.contains("provider=feishu-main"));
                    assert!(first_line.contains("requester_session=feishu-main%3Aou_1"));
                    assert!(first_line.contains("exclude=feishu-main%3Aou_1"));
                    json!({ "workspaceDir": ws_str_srv, "sessions": [] })
                } else {
                    assert!(first_line.contains("max_chars=200"));
                    assert!(first_line.contains("provider=feishu-main"));
                    assert!(first_line.contains("requester_session=feishu-main%3Aou_1"));
                    json!({
                        "session": { "sessionKey": "wx-main:wx_owner", "providerType": "weixin", "scope": "direct", "status": "idle" },
                        "tail": 10,
                        "totalTurns": 0,
                        "turns": []
                    })
                };
                let body_str = body.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_str.len(),
                    body_str
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
        });

        handle_agent_command(
            "127.0.0.1",
            port,
            AgentCommands::Sessions {
                action: None,
                adapter: None,
                workspace: Some(ws_path.clone()),
                provider: None,
                requester_session: None,
                exclude: None,
                limit: 10,
                json: false,
            },
        )
        .expect("list peer sessions");

        handle_agent_command(
            "127.0.0.1",
            port,
            AgentCommands::Sessions {
                action: Some(AgentSessionsCommands::Read {
                    session_key: "wx-main:wx_owner".into(),
                    tail: 6,
                    max_chars: None,
                    workspace: Some(ws_path),
                    provider: None,
                    requester_session: None,
                    json: false,
                }),
                adapter: None,
                workspace: None,
                provider: None,
                requester_session: None,
                exclude: None,
                limit: 20,
                json: false,
            },
        )
        .expect("read peer session");

        handle_agent_command(
            "127.0.0.1",
            port,
            AgentCommands::Sessions {
                action: None,
                adapter: None,
                workspace: None,
                provider: Some("feishu-main".into()),
                requester_session: Some("feishu-main:ou_1".into()),
                exclude: Some("feishu-main:ou_1".into()),
                limit: 10,
                json: false,
            },
        )
        .expect("list empty peer sessions");

        handle_agent_command(
            "127.0.0.1",
            port,
            AgentCommands::Sessions {
                action: Some(AgentSessionsCommands::Read {
                    session_key: "wx-main:wx_owner".into(),
                    tail: 10,
                    max_chars: Some(200),
                    workspace: None,
                    provider: Some("feishu-main".into()),
                    requester_session: Some("feishu-main:ou_1".into()),
                    json: false,
                }),
                adapter: None,
                workspace: None,
                provider: None,
                requester_session: None,
                exclude: None,
                limit: 20,
                json: false,
            },
        )
        .expect("read empty peer session");

        handle.join().unwrap();
    }
}
