use super::{print_im_help, print_im_send_help};

pub(crate) fn is_im_context_help_request(args: &[String]) -> bool {
    if args.first().is_some_and(|group| group == "send") {
        // The send parser consumes option values before checking the next token,
        // so content such as `--text -h` is not mistaken for a help request.
        return false;
    }

    if args.get(1).is_some_and(|value| value == "help") {
        return true;
    }

    let mut index = 1;
    while let Some(value) = args.get(index) {
        if matches!(value.as_str(), "--help" | "-h") {
            return true;
        }
        index += if im_option_takes_value(value) { 2 } else { 1 };
    }
    false
}

fn im_option_takes_value(value: &str) -> bool {
    !value.contains('=')
        && matches!(
            value,
            "--type"
                | "--app-id"
                | "--secret"
                | "--display-name"
                | "--enabled"
                | "--owner-open-id"
                | "--owner-auth-enabled"
                | "--owner-auth"
                | "--non-owner-dm-policy"
                | "--enable-long-connection"
                | "--runner"
                | "--agent-runner"
                | "--agent-runner-id"
                | "--mode"
                | "--security-mode"
                | "--workspace-allowed-path"
                | "--work-dir"
                | "--project"
                | "--ttl"
                | "--ttl-seconds"
                | "--version"
                | "--id"
                | "--manager-session-scope"
                | "--manager-workspace"
                | "--manager-max-concurrency"
                | "--chat-max-concurrency"
                | "--show-worker-progress-card"
                | "--group-reply-in-thread"
                | "--brand"
                | "--provider"
                | "--receive-id-type"
                | "--receive-id"
                | "--reply-to"
                | "--reply-to-message-id"
                | "--msg-type"
                | "--target"
                | "--event"
                | "--chat-id"
                | "--user-id"
                | "--keyword"
                | "--regex"
                | "--script-file"
                | "--script"
                | "--delivery"
                | "--delivery-mode"
                | "--reply"
                | "--timeout-ms"
                | "--target-mode"
                | "--idempotency-key"
                | "--concurrency-policy"
                | "--retry-max"
                | "--retry-delay-ms"
                | "--cron"
                | "--every"
                | "--at"
                | "--in"
                | "--timezone"
                | "--agent-prompt"
                | "--agent-prompt-file"
                | "--agent-session-key"
                | "--agent-work-dir"
                | "--agent-system-prompt"
                | "--agent-model"
                | "--agent-profile"
                | "--agent-profile-v2"
                | "--agent-sandbox"
                | "--agent-reasoning-effort"
                | "--agent-reasoning-summary"
                | "--agent-approval-policy"
                | "--agent-timeout-secs"
                | "--agent-local-provider"
                | "--agent-output-schema"
                | "--agent-color"
                | "--agent-add-dir"
                | "--agent-config"
                | "--agent-enable"
                | "--agent-disable"
                | "--cwd"
                | "--direction"
                | "--source"
                | "--format"
                | "--emoji"
                | "--reaction-id"
                | "--thread-id"
                | "--limit"
                | "--since"
                | "--until"
                | "--sort"
                | "--page-token"
                | "--page-size"
                | "--contains"
                | "--file-key"
                | "--out"
                | "--thread"
                | "--text"
                | "--post"
                | "--post-file"
                | "--card-file"
                | "--card-json"
        )
}

pub(super) fn print_im_context_help(args: &[String]) {
    let group = args.first().map(String::as_str).unwrap_or("");
    let action = args.get(1).map(String::as_str);

    match (group, action) {
        ("provider", Some("add")) => println!(
            "Usage: bifrost im provider add <ID> --type <feishu|weixin|wechat> [--app-id <ID>] [--secret <SECRET>] [--display-name <NAME>] [--enabled <BOOL>|--enable|--disable] [--owner-open-id <ID>] [--owner-auth <BOOL>|--owner-auth-enabled <BOOL>] [--non-owner-dm-policy <deny|allow|create_group>] [--enable-long-connection <BOOL>] [--runner <RUNNER>] [--work-dir <PATH>] [--mode <manager|direct>] [--security-mode <owner_manager|workspace_scoped|strict_application>] [--workspace-allowed-path <PATH>]... [--manager-session-scope <per_conversation|unified>] [--manager-workspace <PATH>] [--manager-max-concurrency <N>] [--chat-max-concurrency <N>] [--show-worker-progress-card <BOOL>] [--group-reply-in-thread <BOOL>] [--brand <BRAND>] [--json]\n\n--security-mode defaults to owner_manager (workspace_scoped restricts writes to Manager workspace + --workspace-allowed-path; strict_application locks down connected Manager inbox to authorized plugins & temporary local grants).\n--manager-session-scope defaults to per_conversation (concurrent per-conversation Manager sessions with Workspace Peer awareness; pass unified to collapse Owner entry points into one session)."
        ),
        ("provider", Some("update")) => println!(
            "Usage: bifrost im provider update <ID> [--display-name <NAME>] [--app-id <ID>] [--secret <SECRET>] [--enabled <BOOL>|--enable|--disable] [--owner-open-id <ID>] [--owner-auth <BOOL>|--owner-auth-enabled <BOOL>] [--non-owner-dm-policy <deny|allow|create_group>] [--enable-long-connection <BOOL>] [--runner <RUNNER>] [--work-dir <PATH>] [--mode <manager|direct>] [--security-mode <owner_manager|workspace_scoped|strict_application>] [--workspace-allowed-path <PATH>]... [--clear-workspace-allowed-paths] [--manager-session-scope <per_conversation|unified>] [--manager-workspace <PATH>] [--manager-max-concurrency <N>] [--chat-max-concurrency <N>] [--show-worker-progress-card <BOOL>] [--group-reply-in-thread <BOOL>] [--json]\n\n--security-mode defaults to owner_manager (workspace_scoped restricts writes to Manager workspace + --workspace-allowed-path; strict_application locks down connected Manager inbox to authorized plugins & temporary local grants).\n--manager-session-scope defaults to per_conversation (concurrent per-conversation Manager sessions with Workspace Peer awareness; pass unified to collapse Owner entry points into one session)."
        ),
        ("provider", Some("enable" | "disable")) => println!(
            "Usage: bifrost im provider {} <ID> [--json]",
            action.unwrap_or_default()
        ),
        ("security", Some("status")) => println!(
            "Usage: bifrost im security status [--provider <ID>] [--json]\n\nInspects Manager security snapshot, effective permission level, sandbox availability, Owner binding, and pending approvals (alias for `bifrost agent security status`)."
        ),
        ("security", Some("configure")) => println!(
            "Usage:\n  bifrost im security configure application [--provider <ID>] [--version <VER>] [--json]\n  bifrost im security configure development --project <NAME> --ttl <60..=3600> [--provider <ID>] [--version <VER>] [--json]\n  bifrost im security configure management --ttl <60..=3600> [--provider <ID>] [--version <VER>] [--json]\n\nConfigures temporary Manager permission scope for a strict_application provider (alias for `bifrost agent security configure`)."
        ),
        ("security", Some("bind")) => println!(
            "Usage: bifrost im security bind <PAIRING_ID> [--provider <ID>] [--version <VER>] [--json]\n\nConfirms Owner DM pairing binding after configuring management mode."
        ),
        ("security", Some("revoke")) => println!(
            "Usage: bifrost im security revoke [--provider <ID>] [--version <VER>] [--json]\n\nImmediately revokes active permissions back to application mode and clears pending requests."
        ),
        ("security", Some("pending")) => println!(
            "Usage: bifrost im security pending [--provider <ID>] [--json]\n\nLists pending high-risk operations awaiting local admin approval."
        ),
        ("security", Some("approve" | "reject")) => println!(
            "Usage: bifrost im security {} <APPROVAL_ID> [--provider <ID>] [--version <VER>] [--json]",
            action.unwrap_or_default()
        ),
        ("security", Some("audit")) => println!(
            "Usage: bifrost im security audit [--provider <ID>] [--limit <N>] [--json]\n\nLists recent security audit records for the provider."
        ),
        ("security", _) => println!(
            "Usage: bifrost im security <status|configure|bind|revoke|pending|approve|reject|audit> [OPTIONS]\n\nManages IM Agent Manager security permissions, Owner binding, approvals, and audit logs (alias for `bifrost agent security`)."
        ),
        ("owner-grants", Some("list")) => {
            println!("Usage: bifrost im owner-grants list --provider <ID> [--json]")
        }
        ("owner-grants", Some("revoke")) => {
            println!("Usage: bifrost im owner-grants revoke <GRANT_ID> --provider <ID> [--json]")
        }
        ("owner-grants", Some("clear")) => {
            println!("Usage: bifrost im owner-grants clear --provider <ID> [--json]")
        }
        ("owner-grants", _) => {
            println!("Usage: bifrost im owner-grants <list|revoke|clear> --provider <ID> [--json]")
        }
        ("provider", Some("list")) => println!(
            "Usage: bifrost im provider list [--json]"
        ),
        ("provider", Some("get")) => println!(
            "Usage: bifrost im provider get <ID> [--json]"
        ),
        ("provider", Some("delete" | "status")) => println!(
            "Usage: bifrost im provider {} <ID> [--json]",
            action.unwrap_or_default()
        ),
        ("provider", Some("capabilities")) => println!(
            "Usage: bifrost im provider capabilities <ID> [--format human|json|json-pretty]"
        ),
        ("provider", Some("scopes")) => println!(
            "Usage: bifrost im provider scopes <PROVIDER_ID> [--format human|json|json-pretty]\n\nLists granted and ungranted Feishu application permission scopes via GET /application/v6/scopes."
        ),
        ("provider", _) => println!(
            "Usage: bifrost im provider <list|get|add|update|enable|disable|delete|status|capabilities|scopes>"
        ),
        ("send", _) => print_im_send_help(),
        ("recall", _) => println!(
            "Usage: bifrost im recall <MESSAGE_ID> [--provider <ID>] [--allow-non-self] [--format human|json|json-pretty]\n\nRecalls a Feishu message. By default only self-sent bot messages are allowed; non-self messages are rejected unless --allow-non-self is passed AND enabled in provider config."
        ),
        ("edit", _) => println!(
            "Usage: bifrost im edit <MESSAGE_ID> (--text <TEXT> | --post <MARKDOWN> | --post-file <PATH> | --card-file <PATH> | --card-json <JSON>) [--provider <ID>] [--format human|json|json-pretty]\n\nEdits a previously sent text/post message (PUT /im/v1/messages/:id, max 20 edits) or patches an interactive card (PATCH /im/v1/messages/:id)."
        ),
        ("reaction", Some("add")) => println!(
            "Usage: bifrost im reaction add <MESSAGE_ID> --emoji <EMOJI> [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("reaction", Some("list")) => println!(
            "Usage: bifrost im reaction list <MESSAGE_ID> [--emoji <EMOJI>] [--self-only] [--page-size <N>] [--page-token <TOKEN>] [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("reaction", Some("delete")) => println!(
            "Usage: bifrost im reaction delete <MESSAGE_ID> (--reaction-id <RID> | --emoji <EMOJI>) [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("reaction", _) => println!(
            "Usage: bifrost im reaction <add|list|delete> <MESSAGE_ID> [OPTIONS]"
        ),
        ("read", _) => println!(
            "Usage: bifrost im read <MESSAGE_ID> [--expand-forward | --no-expand-forward] [--provider <ID>] [--format human|json|json-pretty]\n\nFetches a single message from Feishu OpenAPI (including interactive card text and merge_forward expansion)."
        ),
        ("pin", Some("add")) => println!(
            "Usage: bifrost im pin add <MESSAGE_ID> [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("pin", Some("delete")) => println!(
            "Usage: bifrost im pin delete <MESSAGE_ID> [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("pin", Some("list")) => println!(
            "Usage: bifrost im pin list --chat-id <CHAT_ID> [--page-size <N>] [--page-token <TOKEN>] [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("pin", _) => println!("Usage: bifrost im pin <add|delete|list> [OPTIONS]"),
        ("chat", Some("list")) => println!(
            "Usage: bifrost im chat list [--page-size <N>] [--page-token <TOKEN>] [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("chat", Some("info")) => println!(
            "Usage: bifrost im chat info <CHAT_ID> [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("chat", Some("members")) => println!(
            "Usage: bifrost im chat members <CHAT_ID> [--limit <N>] [--contains <OPEN_ID>] [--page-token <TOKEN>] [--provider <ID>] [--format human|json|json-pretty]"
        ),
        ("chat", _) => println!("Usage: bifrost im chat <list|info|members> [OPTIONS]"),
        ("media", Some("download")) | ("media", _) => println!(
            "Usage: bifrost im media download <MESSAGE_ID> --file-key <KEY> --type <image|file> --out <LOCAL_PATH> [--provider <ID>] [--format human|json|json-pretty]\n\nDownloads message image/file attachments directly to --out (binary bytes are never written to stdout)."
        ),
        ("forward", _) => println!(
            "Usage:\n  bifrost im forward <MESSAGE_ID> <DESTINATION> [--provider <ID>] [--format human|json|json-pretty]\n  bifrost im forward --merge <MSG_ID_1> <MSG_ID_2>... <DESTINATION> [--provider <ID>] [--format human|json|json-pretty]\n  bifrost im forward --thread <THREAD_ID> <DESTINATION> [--provider <ID>] [--format human|json|json-pretty]\n\nDESTINATION (choose exactly one):\n  --owner | --target <ALIAS> | --chat-id <CHAT_ID> | --receive-id-type <TYPE> --receive-id <ID>"
        ),
        ("target", Some("add")) => println!(
            "Usage: bifrost im target add <ID> [--provider <ID>] --receive-id-type <TYPE> --receive-id <ID> [--display-name <NAME>] [--msg-type <TYPE>]"
        ),
        ("target", Some("update")) => println!(
            "Usage: bifrost im target update <ID> [--receive-id <ID>] [--display-name <NAME>] [--enabled <BOOL>]"
        ),
        ("target", Some("delete")) => println!("Usage: bifrost im target delete <ID>"),
        ("target", _) => println!("Usage: bifrost im target <list|add|update|delete>"),
        ("route", Some("add")) => println!(
            "Usage: bifrost im route add <ID> [--provider <ID>] [--event <TYPE>] [--chat-id <ID>] [--user-id <ID>] [--keyword <TEXT>] [--regex <REGEX>] [--script-file <PATH>|--script <TEXT>] [--reply <MODE>] [--timeout-ms <MS>]"
        ),
        ("route", Some("pause" | "resume" | "delete")) => println!(
            "Usage: bifrost im route {} <ID>",
            action.unwrap_or_default()
        ),
        ("route", _) => println!("Usage: bifrost im route <list|add|pause|resume|delete>"),
        ("schedule", Some("pause" | "resume" | "run" | "logs" | "delete")) => {
            println!(
                "Usage: bifrost im schedule {} <ID>",
                action.unwrap_or_default()
            )
        }
        ("schedule", Some("preview" | "add" | "update")) => println!(
            "Usage: bifrost im schedule {} <ID> [--provider <ID>] [--target <ID>] [--cron <EXPR>|--every <DUR>|--at <TS>|--in <DUR>] [--script <CMD>|--script-file <PATH>] [--delivery <always|auto|on_failure_only|silent>] [OPTIONS]",
            action.unwrap_or_default()
        ),
        ("schedule", _) => println!(
            "Usage: bifrost im schedule <list|preview|add|update|pause|resume|run|logs|delete>"
        ),
        ("history", Some("messages")) => println!(
            "Usage: bifrost im history messages (--chat-id <CHAT_ID> | --thread-id <THREAD_ID>) [--limit <1..100>] [--since <RFC3339|unix>] [--until <RFC3339|unix>] [--sort asc|desc] [--page-token <TOKEN>] [--provider <ID>] [--format human|json|json-pretty]\n\nFetches remote chat or thread history directly from Feishu OpenAPI (default limit: 20, hard max: 100).\nNote: Use 'bifrost im messages list' to inspect LOCAL gateway SQLite/JSON message logs instead."
        ),
        ("history", _) => println!(
            "Usage: bifrost im history <events|runs|messages>\n\n  events    Local IM Gateway event log\n  runs      Local IM Gateway scheduled/route task runs\n  messages  Fetch remote Feishu chat/thread message history via OpenAPI (distinct from local 'bifrost im messages list')"
        ),
        ("messages", Some("list")) => println!(
            "Usage: bifrost im messages list [--provider <ID>] [--direction inbound|outbound] [--source user|bot]\n\nReads LOCAL Bifrost gateway message logs (inbound/outbound records stored locally).\nNote: To fetch remote Feishu chat/thread history from OpenAPI, use 'bifrost im history messages'."
        ),
        ("messages", Some("clear")) => {
            println!("Usage: bifrost im messages clear <provider-id>")
        }
        ("messages", _) => println!(
            "Usage: bifrost im messages <list|clear>\n\nManages LOCAL Bifrost gateway message logs (for remote Feishu OpenAPI history, use 'bifrost im history messages')."
        ),
        _ => print_im_help(),
    }
}
