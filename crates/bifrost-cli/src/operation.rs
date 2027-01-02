//! Authorization at the process boundary, before logging, target resolution,
//! update checks or dispatch. Environment flags can only decrease authority.
mod registry;
#[cfg(test)]
mod tests;

use crate::cli::{Cli, ClientTargetCli};
use bifrost_command::operation::{authorize, Caller, Operation};
use clap::{error::ErrorKind, parser::ValueSource, ArgMatches, CommandFactory, FromArgMatches};
use std::ffi::OsString;

pub(crate) use registry::tool;

// Transport controls, embedded actions and file side effects take precedence
// over the base read operation on both surfaces.
fn browser_data(action: Option<&str>) -> Operation {
    match action {
        Some("clear" | "remove") => Operation::Delete,
        Some("set") => Operation::Credential,
        Some("get") | None => Operation::SensitiveRead,
        _ => Operation::Unknown,
    }
}

pub(crate) fn mcp_operation(name: &str, args: &serde_json::Value) -> Operation {
    use Operation::*;
    let op = tool(name);
    if op == Unknown {
        return Unknown;
    }
    if ["device", "target", "endpoint"]
        .iter()
        .any(|k| args.get(*k).is_some())
    {
        return RemoteExec;
    }
    if args.get("output").is_some() || args.get("download_dir").is_some() {
        return Export;
    }
    match name {
        "browser_cookies" | "browser_storage" => {
            browser_data(args.get("action").and_then(|a| a.as_str()))
        }
        "browser_network" | "browser_console" if args["clear"] == true => Delete,
        "browser_network_detail" if args["include_body"] != false => TrafficContent,
        _ => op,
    }
}

fn config_write(key: &str) -> Operation {
    use crate::commands::config::{keys::ConfigKey::*, vpn_tuning};
    if vpn_tuning::is_vpn_key(key) {
        return Operation::Vpn;
    }
    match key.parse() {
        Ok(AccessUserPassAccounts) => Operation::Credential,
        Ok(
            AccessMode
            | AccessAllowLan
            | AccessUserPassEnabled
            | AccessUserPassLoopbackRequiresAuth
            | TlsEnabled
            | TlsUnsafeSsl
            | TlsExclude
            | TlsInclude
            | TlsAppExclude
            | TlsAppInclude
            | TlsIpExclude
            | TlsIpInclude,
        ) => Operation::Permission,
        Ok(_) => Operation::Config,
        Err(_) => Operation::Unknown,
    }
}

pub(crate) fn caller() -> Caller {
    let caller = Caller::from_env();
    if caller == Caller::Direct
        && [
            "BIFROST_MAILBOX_CAPABILITY",
            "BIFROST_PARENT_SESSION",
            "BIFROST_EXTERNAL_CLI_WORKER",
            "BIFROST_IM_GATEWAY_WORKER",
            "BIFROST_WORKER_KIND",
            "BIFROST_WORKER_STARTUP_TOKEN",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| v != "0"))
    {
        return Caller::Untrusted;
    }
    caller
}

pub(crate) fn check(caller: Caller, op: Operation) -> Result<(), String> {
    authorize(caller, op).map_err(|reason| format!("{}: {reason}", op.id()))
}

pub(crate) fn guard_helper(op: Operation) {
    if let Err(error) = check(caller(), op) {
        eprintln!("{error}");
        std::process::exit(2);
    }
}

// ArgMatches::ids also contains synthetic ArgGroup identifiers. Enumerate
// the actual options instead and test equality with the parser's arguments.
const GLOBALS: &[&str] = &[
    "version",
    "port",
    "device",
    "host",
    "socks5_port",
    "log_level",
    "log_output",
    "log_dir",
    "log_retention_days",
];

fn explicit(m: &ArgMatches, id: &str) -> bool {
    m.try_contains_id(id).is_ok() && m.value_source(id) == Some(ValueSource::CommandLine)
}

fn any(m: &ArgMatches, ids: &[&str]) -> bool {
    ids.iter().any(|id| explicit(m, id))
}

fn path<'a>(mut m: &'a ArgMatches, prefix: &[&'a str]) -> (Vec<&'a str>, &'a ArgMatches) {
    let mut names = prefix.to_vec();
    while let Some((name, child)) = m.subcommand() {
        names.push(name);
        m = child;
    }
    (names, m)
}

// IM has its own non-Clap dispatcher with trailing positional subcommands.
fn im(m: &ArgMatches) -> Operation {
    use Operation::*;
    let raw = m
        .get_many::<String>("args")
        .into_iter()
        .flatten()
        .cloned()
        .collect::<Vec<_>>();
    if crate::commands::im::is_im_context_help_request(&raw) {
        return Help;
    }
    let mut args = raw.iter().map(String::as_str);
    match (args.next(), args.next()) {
        (None | Some("help" | "-h" | "--help"), _) => Help,
        (Some("provider"), Some("add" | "update" | "enable" | "disable")) => Credential,
        (Some("provider"), Some("get" | "list" | "status" | "capabilities" | "scopes")) => {
            SensitiveRead
        }
        (Some("target"), Some("list")) => SensitiveRead,
        (Some("target"), Some("add" | "update")) => Provider,
        (Some("provider" | "target" | "route" | "schedule"), Some("delete"))
        | (Some("messages"), Some("clear")) => Delete,
        (Some("owner-grants"), Some("list" | "revoke" | "clear"))
        | (
            Some("security"),
            Some(
                "status" | "configure" | "bind" | "revoke" | "pending" | "approve" | "reject"
                | "audit",
            ),
        )
        | (Some("owner-approval-hook"), None) => Permission,
        (Some("send" | "edit" | "forward" | "recall"), _)
        | (Some("reaction" | "pin"), Some("add" | "delete")) => MessageSend,
        (Some("read"), _)
        | (Some("reaction" | "pin" | "messages" | "route"), Some("list"))
        | (Some("history"), Some("events" | "runs" | "messages"))
        | (Some("chat"), Some("list" | "info" | "members"))
        | (Some("schedule"), Some("logs" | "list")) => SensitiveRead,
        (Some("media"), Some("download")) => Export,
        (Some("route"), Some("add" | "pause" | "resume")) => Script,
        (Some("schedule"), Some("add" | "update" | "preview" | "pause" | "resume" | "run")) => {
            Schedule
        }
        _ => Unknown,
    }
}

fn classify_path(root: &ArgMatches, names: &[&str], leaf: &ArgMatches) -> Operation {
    use Operation::*;
    let op = registry::command(names);
    if op == Unknown {
        return Unknown;
    }
    if op == Mcp {
        // Neither an explicit endpoint nor a legacy relay flag can turn
        // the stdio protocol container into an authenticated executor.
        if any(
            leaf,
            &[
                "remote",
                "target",
                "endpoint",
                "client_id",
                "relay_url",
                "allow_insecure_http",
            ],
        ) || explicit(root, "device")
        {
            return Unknown;
        }
        return Mcp;
    }
    let op = match names {
        ["im"] => im(leaf),
        ["config", "set" | "add" | "remove"] => leaf
            .get_one::<String>("key")
            .map_or(Unknown, |key| config_write(key)),
        ["agent", "schedule", _] if any(leaf, &["check_cmd", "check_script_file"]) => Script,
        ["browser", "cookies" | "storage"] => {
            browser_data(leaf.get_one::<String>("action").map(String::as_str))
        }
        ["browser", "network" | "console"] if explicit(leaf, "clear") => Delete,
        ["browser", "network-detail"] if leaf.get_flag("include_body") => TrafficContent,
        _ if op == SensitiveRead && any(leaf, &["output", "download_dir"]) => Export,
        ["plugin", "install"] | ["plugin", "release", "install"]
            if explicit(leaf, "confirm_permissions") =>
        {
            Permission
        }
        ["search"] | ["traffic", "search"]
            if !explicit(leaf, "url")
                || any(
                    leaf,
                    &[
                        "headers",
                        "body",
                        "req_header",
                        "res_header",
                        "req_body",
                        "res_body",
                        "include",
                        "req_json",
                        "res_json",
                        "req_header_eq",
                        "res_header_eq",
                        "interactive",
                    ],
                ) =>
        {
            TrafficContent
        }
        ["start"] if any(leaf, &["system_proxy", "cli_proxy"]) => Proxy,
        ["start"] if any(leaf, &["vpn", "vpn_bind", "vpn_name", "wireguard_port"]) => Vpn,
        _ => op,
    };
    let routed = explicit(root, "device")
        || root.subcommand().is_some_and(|(group, args)| match group {
            "browser" | "computer" | "repl" => any(args, &["target", "remote", "endpoint"]),
            "devtools" | "notify" | "diagnostics" | "breakpoint" | "replay" => {
                explicit(args, "device")
            }
            _ => false,
        });
    if op != Unknown && routed {
        RemoteExec
    } else {
        op
    }
}

fn check_matches(root: &ArgMatches, prefix: &[&str]) -> Result<Operation, String> {
    let (names, leaf) = path(root, prefix);
    let op = classify_path(root, &names, leaf);
    let mut who = caller();
    // The host starts its own worker with a process-kind marker. Never
    // clear any explicit Manager, agent or delegation restriction.
    if matches!(
        names.as_slice(),
        ["auxiliary-worker"] | ["agent", "external-runner-worker"]
    ) && Caller::from_env() == Caller::Direct
        && std::env::var_os("BIFROST_MAILBOX_CAPABILITY").is_none()
        && std::env::var_os("BIFROST_PARENT_SESSION").is_none()
    {
        who = Caller::Direct;
    }
    if op == Operation::Mailbox && who != Caller::Direct {
        // Only the server can verify the grant. Relay mode has no general
        // mailbox access or HTTP fallback, and only carries report frames.
        let relay = std::env::var_os("BIFROST_WORKER_RELAY").is_some();
        let capability = std::env::var("BIFROST_MAILBOX_CAPABILITY")
            .ok()
            .is_some_and(|s| uuid::Uuid::parse_str(&s).is_ok());
        if !crate::commands::client::is_active()
            && ((relay && names.as_slice() == ["agent", "report"]) || (!relay && capability))
        {
            who = Caller::Mailbox;
        }
    }
    if (who != Caller::Direct || op == Operation::Mcp)
        && GLOBALS.iter().any(|&id| {
            explicit(root, id)
                && !(who == Caller::Mailbox
                    && (id == "port"
                        || (id == "host"
                            && root.get_one::<String>(id).is_some_and(|h| h == "127.0.0.1"))))
        })
        && prefix.is_empty()
    {
        return Err("explicit global options not authorized in this context".into());
    }
    check(who, op)?;
    Ok(op)
}

pub(crate) fn parse<T: CommandFactory + FromArgMatches>(
    args: impl IntoIterator<Item = OsString>,
    prefix: &[&str],
) -> Result<(T, Operation), clap::Error> {
    let mut matches = T::command().try_get_matches_from(args).map_err(|err| {
        if caller() == Caller::Direct
            || matches!(
                err.kind(),
                ErrorKind::DisplayVersion | ErrorKind::DisplayHelp
            )
        {
            err
        } else {
            clap::Error::raw(ErrorKind::InvalidValue, "invalid command or arguments\n")
        }
    })?;
    let op = check_matches(&matches, prefix)
        .map_err(|e| clap::Error::raw(ErrorKind::InvalidValue, format!("{e}\n")))?;
    Ok((T::from_arg_matches_mut(&mut matches)?, op))
}

pub(crate) fn register() {
    bifrost_admin::owner_command::register(classify);
}

// Pure callback for the host. Only the server can authenticate a human
// and bind the exact argv to a current management context.
fn classify(args: &[String]) -> Option<Operation> {
    let matches = match Cli::command()
        .try_get_matches_from(std::iter::once("bifrost").chain(args.iter().map(String::as_str)))
    {
        Ok(m) => m,
        Err(e) => {
            return match e.kind() {
                ErrorKind::DisplayHelp => Some(Operation::Help),
                ErrorKind::DisplayVersion => Some(Operation::Version),
                _ => None,
            }
        }
    };
    // The host may prefix its own port. Reject global redirection, including
    // a second port interpreted by a nested parser instead of the root.
    if GLOBALS
        .iter()
        .any(|&id| id != "port" && explicit(&matches, id))
    {
        return None;
    }
    let (names, leaf) = path(&matches, &[]);
    if explicit(leaf, "port")
        || (matches!(
            names.first(),
            Some(&("devtools" | "notify" | "diagnostics" | "breakpoint" | "replay"))
        ) && explicit(leaf, "device"))
        || explicit(leaf, "relay_url")
        || (names.first() == Some(&"client") && explicit(leaf, "target"))
    {
        return None;
    }
    let op = classify_path(&matches, &names, leaf);
    match names.as_slice() {
        []
        | ["auxiliary-worker" | "app-icon-worker" | "self-update" | "windows-upgrade-handoff"]
        | ["agent", "external-runner-worker"]
        | ["remote", "browser-host"]
        | ["system-proxy", "lifecycle-helper" | "cleanup" | "cleanup-daemon" | "repair-lock"] => {
            return None
        }
        ["im"] if leaf.get_many::<String>("args")?.next()?.as_str() == "owner-approval-hook" => {
            return None
        }
        ["client"] => {
            let mut nested = leaf.get_many::<OsString>("args")?.cloned();
            let first = nested.next()?;
            if first == "target" {
                let target = ClientTargetCli::command()
                    .try_get_matches_from(std::iter::once(first).chain(nested))
                    .ok()?;
                let (path, _) = path(&target, &["client", "target"]);
                return Some(registry::command(&path)).filter(|v| *v != Operation::Unknown);
            }
            let mut inner = Cli::command()
                .try_get_matches_from([OsString::from("bifrost"), first].into_iter().chain(nested))
                .ok()?;
            let (path, leaf) = path(&inner, &[]);
            if any(&inner, GLOBALS)
                || explicit(leaf, "port")
                || explicit(leaf, "device")
                || (path == ["im"]
                    && leaf.get_many::<String>("args")?.next()?.as_str() == "owner-approval-hook")
            {
                return None;
            }
            if matches!(
                classify_path(&inner, &path, leaf),
                Operation::Unknown | Operation::Mcp
            ) {
                return None;
            }
            let cli = Cli::from_arg_matches_mut(&mut inner).ok()?;
            crate::commands::client::validate_client_command(cli.command.as_ref()?).ok()?;
        }
        _ => {}
    }
    (!matches!(op, Operation::Unknown | Operation::Mcp)).then_some(op)
}
