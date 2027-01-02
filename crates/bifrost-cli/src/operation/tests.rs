use super::*;
use crate::commands::remote_mcp::mcp_tools_schema_for_mode;
use bifrost_command::operation::Risk;
use clap::Command;

const REPORT: &str = include_str!("../../../../design/cli-operation-matrix.md");

fn walk(cmd: &Command, names: &mut Vec<String>, rows: &mut Vec<String>) {
    let path = names.iter().map(String::as_str).collect::<Vec<_>>();
    let op = registry::command(&path);
    assert_ne!(op, Operation::Unknown, "unregistered path {path:?}");
    let aliases = cmd.get_all_aliases().collect::<Vec<_>>().join(", ");
    let kind = if cmd.is_hide_set() {
        "hidden"
    } else if cmd.is_subcommand_required_set() {
        "group"
    } else if cmd.has_subcommands() {
        "default"
    } else {
        "leaf"
    };
    let name = if path.is_empty() {
        "(default)".to_owned()
    } else {
        path.join(" ")
    };
    rows.push(format!(
        "| `{name}` | {aliases} | {kind} | `{}` | {:?} |",
        op.id(),
        op.risk()
    ));
    assert!(!op.approval_for(Caller::Owner));
    assert!(authorize(Caller::Owner, op).is_ok());
    assert_eq!(authorize(Caller::Plugin, op).is_ok(), op.risk() <= Risk::L1);
    assert_eq!(
        authorize(Caller::Untrusted, op).is_ok(),
        op.risk() == Risk::L0
    );
    for child in cmd.get_subcommands() {
        names.push(child.get_name().to_owned());
        walk(child, names, rows);
        names.pop();
    }
}

#[test]
fn all_cli_and_mcp_paths_are_registered_and_documented() {
    crate::run_with_large_stack(|| {
        let cli = Cli::command();
        assert_eq!(
            cli.get_arguments()
                .map(|a| a.get_id().as_str())
                .collect::<Vec<_>>(),
            GLOBALS
        );
        let mut rows = vec![];
        walk(&Cli::command(), &mut vec![], &mut rows);
        walk(
            &ClientTargetCli::command(),
            &mut vec!["client".into(), "target".into()],
            &mut rows,
        );
        for mode in ["full", "repl"] {
            for t in mcp_tools_schema_for_mode(mode).as_array().unwrap() {
                let name = t["name"].as_str().unwrap();
                if name == "plugin" {
                    continue;
                }
                let op = tool(name);
                assert_ne!(op, Operation::Unknown, "unregistered MCP tool {name}");
                assert!(authorize(Caller::Untrusted, op).is_err());
                assert!(authorize(Caller::Plugin, op).is_err());
                if mode == "full" {
                    rows.push(format!(
                        "| `{name}` | | MCP | `{}` | {:?} |",
                        op.id(),
                        op.risk()
                    ));
                }
            }
        }
        let documented = REPORT.lines().collect::<std::collections::HashSet<_>>();
        let missing = rows
            .iter()
            .filter(|r| !documented.contains(r.as_str()))
            .collect::<Vec<_>>();
        for row in &missing {
            println!("{row}");
        }
        assert!(
            missing.is_empty(),
            "update design/cli-operation-matrix.md with the rows above"
        );
        assert_eq!(tool("browser_unregistered"), Operation::Unknown);
        assert_eq!(
            registry::command(&["plugin", "new-action"]),
            Operation::Unknown
        );
    });
}

fn classify_args(args: &[&str]) -> Option<Operation> {
    bifrost_admin::owner_command::classify(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
}

#[test]
fn authenticated_host_uses_real_parser_and_never_approves_unknown_commands() {
    crate::run_with_large_stack(|| {
        register();
        use Operation::*;
        for (args, op) in [
            (
                &["-p", "12345", "traffic", "clear", "--yes"][..],
                TrafficClear,
            ),
            (&["--version"], Version),
            (&["--help"], Help),
            (&["st"], AdminRead),
            (&["sp", "status"], Proxy),
            (&["plugin", "list"], PluginList),
            (&["plugin", "dev", "check", "project"], ProjectCheck),
            (&["plugin", "install", "project"], PluginInstall),
            (
                &["plugin", "install", "project", "--confirm-permissions"],
                Permission,
            ),
            (
                &[
                    "plugin",
                    "run",
                    "one",
                    "read",
                    "--input",
                    r#"{"op":"install"}"#,
                ],
                PluginRun,
            ),
            (&["agent", "stop", "tid"], TaskStop),
            (&["traffic", "get", "1"], TrafficContent),
            (&["traffic", "export", "1"], Export),
            (&["search", "needle"], TrafficContent),
            (&["traffic", "search", "--url", "needle"], Search),
            (&["search", "--url", "--headers", "needle"], TrafficContent),
            (&["im", "provider", "--help"], Help),
            (&["client", "st"], RemoteExec),
            (&["client", "target", "list"], SensitiveRead),
            (&["im", "provider", "add", "test"], Credential),
            (&["im", "owner-grants", "clear"], Permission),
            (&["im", "messages", "clear"], Delete),
            (&["im", "send", "--text", "-h"], MessageSend),
            (&["im", "history", "messages"], SensitiveRead),
            (&["im", "route", "add"], Script),
            (&["agent", "report", "progress"], Mailbox),
            (&["start", "--system-proxy"], Proxy),
            (&["cfg", "set", "access.allow_lan", "true"], Permission),
            (&["config", "set", "tls.unsafe-ssl", "true"], Permission),
            (&["config", "set", "vpn.test", "true"], Vpn),
            (&["config", "set", "traffic.max-records", "10"], Config),
            (&["browser", "cookies", "--action", "clear"], Delete),
            (
                &[
                    "browser", "storage", "--action", "set", "--key", "a", "--value", "b",
                ],
                Credential,
            ),
            (&["browser", "screenshot", "--output", "example"], Export),
            (&["browser", "network", "--clear"], Delete),
            (&["browser", "network-detail", "abc"], TrafficContent),
            (
                &[
                    "agent",
                    "schedule",
                    "update",
                    "id",
                    "--check-cmd",
                    "example",
                ],
                Script,
            ),
        ] {
            assert_eq!(classify_args(args), Some(op), "{args:?}");
            assert!(authorize(Caller::Owner, op).is_ok());
            assert!(!op.approval_for(Caller::Owner));
        }
        for args in [
            &["not-real"][..],
            &["mcp"],
            &["remote", "mcp"],
            &["client", "mcp"],
            &["client", "im", "owner-approval-hook"],
            &["--device", "other", "st"],
            &["--host", "elsewhere", "status"],
            &["--port", "12345", "traffic", "get", "1", "--port", "22222"],
            &["-p", "12345", "--port", "23456", "st"],
            &["--log-dir", "place", "status"],
            &["client", "im", "unknown"],
            &["im", "owner-approval-hook"],
            &["im", "fake"],
            &["agent", "external-runner-worker"],
            &["__tray"],
            &["__sandbox-worker", "script"],
            &["--port", "99999", "status"],
            &["--port", "12345"],
        ] {
            assert_eq!(classify_args(args), None, "{args:?}");
        }
    });
}

#[test]
fn automation_classification_includes_mutation_output_and_target() {
    use serde_json::json;
    use Operation::*;
    for (name, args, op) in [
        ("browser_storage", json!({}), SensitiveRead),
        ("browser_cookies", json!({"action":"set"}), Credential),
        ("browser_storage", json!({"action":"remove"}), Delete),
        ("browser_storage", json!({"action":"unknown"}), Unknown),
        ("browser_network_detail", json!({}), TrafficContent),
        (
            "browser_network_detail",
            json!({"include_body":false}),
            SensitiveRead,
        ),
        ("browser_console", json!({"clear":true}), Delete),
        ("computer_screenshot", json!({"output":"file"}), Export),
        ("browser_status", json!({"device":"desktop"}), RemoteExec),
        ("browser_unregistered", json!({"device":"desktop"}), Unknown),
    ] {
        assert_eq!(mcp_operation(name, &args), op);
    }
}

#[tokio::test]
async fn oversized_stdio_request_is_rejected_before_dispatch() {
    let line = vec![b' '; 1024 * 1024 + 1];
    let mut out = vec![];
    let result = crate::commands::remote_mcp::run_mcp_async_io_loop(
        line.as_slice(),
        &mut out,
        None,
        None,
        "full",
    )
    .await;
    assert!(result.unwrap_err().to_string().contains("exceeds"));
    assert!(out.is_empty());
}
