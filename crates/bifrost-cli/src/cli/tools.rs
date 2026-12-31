use std::path::PathBuf;

use clap::{Args, Subcommand, ValueHint};

use super::DevtoolsFormat;

#[derive(Args, Debug, Clone, Default)]
pub struct ToolFormatArgs {
    #[arg(
        long = "device",
        global = true,
        value_name = "DEVICE",
        help = "Target saved Client target name, paired Remote Invoke device, or http(s):// Admin URL (local by default)"
    )]
    pub device: Option<String>,
    #[arg(
        long,
        global = true,
        value_enum,
        default_value_t = DevtoolsFormat::Text,
        help = "Output format: text, json, json-pretty, or ndjson"
    )]
    pub format: DevtoolsFormat,
    #[arg(long, global = true, help = "Shorthand for --format json")]
    pub json: bool,
    #[arg(
        long,
        global = true,
        default_value = "30s",
        help = "Operation timeout (e.g. 500ms, 10s, 2m)"
    )]
    pub timeout: String,
}

#[derive(Args, Debug, Clone)]
pub struct BreakpointInvocation {
    #[command(flatten)]
    pub common: ToolFormatArgs,
    #[command(subcommand)]
    pub action: BreakpointCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum BreakpointCommands {
    #[command(about = "Show breakpoint settings and current pending count")]
    Status,
    #[command(about = "Enable live request/response breakpoint interception")]
    Enable,
    #[command(about = "Disable live request/response breakpoint interception")]
    Disable,
    #[command(about = "Update breakpoint settings")]
    Config {
        #[arg(long, help = "Enable or disable breakpoint interception (true/false)")]
        enabled: Option<bool>,
        #[arg(long, help = "Maximum editable body size in bytes")]
        max_body_bytes: Option<usize>,
    },
    #[command(about = "List currently paused requests and responses")]
    Pending,
    #[command(
        about = "Wait until a matching request/response hits a breakpoint (exit 124 on timeout)"
    )]
    Wait {
        #[arg(
            long,
            help = "Filter paused items whose URL/host contains this substring"
        )]
        host: Option<String>,
        #[arg(
            long,
            help = "Filter paused items whose URL/path contains this substring"
        )]
        path: Option<String>,
        #[arg(long, help = "Filter by HTTP method (e.g. GET, POST)")]
        method: Option<String>,
        #[arg(long, value_parser = ["request", "response"], help = "Filter by breakpoint phase: request or response")]
        phase: Option<String>,
        #[arg(long, default_value = "200ms", help = "Poll interval")]
        interval: String,
    },
    #[command(
        about = "Resume or abort a paused breakpoint item with optional header/body/status edits"
    )]
    Resume {
        #[arg(help = "Paused request_id from `breakpoint pending` or `breakpoint wait`")]
        request_id: String,
        #[arg(long, value_parser = ["request", "response"], help = "Breakpoint phase (auto-detected from pending if omitted)")]
        phase: Option<String>,
        #[arg(long, help = "Override HTTP method (request phase only)")]
        method: Option<String>,
        #[arg(long, help = "Override absolute URL (request phase only)")]
        url: Option<String>,
        #[arg(
            long,
            help = "Override response HTTP status 200..=599 (response phase only)"
        )]
        status: Option<u16>,
        #[arg(
            long = "set-header",
            help = "Add or replace header in Name:Value format (repeatable)"
        )]
        set_headers: Vec<String>,
        #[arg(long = "del-header", help = "Remove header by name (repeatable)")]
        del_headers: Vec<String>,
        #[arg(long, help = "Replace body with inline text")]
        body: Option<String>,
        #[arg(long, value_hint = ValueHint::FilePath, help = "Replace body from file")]
        body_file: Option<PathBuf>,
        #[arg(long, help = "Replace body from stdin")]
        stdin: bool,
    },
}

#[derive(Args, Debug, Clone)]
pub struct ReplayInvocation {
    #[command(flatten)]
    pub common: ToolFormatArgs,
    #[command(subcommand)]
    pub action: ReplayCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ReplayCommands {
    #[command(about = "Execute an arbitrary HTTP request through Bifrost proxy and rules")]
    Exec {
        #[arg(help = "HTTP method (GET, POST, PUT, DELETE, PATCH, HEAD, OPTIONS)")]
        method: String,
        #[arg(help = "Target URL")]
        url: String,
        #[arg(
            short = 'H',
            long = "header",
            help = "Request header in Name:Value format (repeatable)"
        )]
        headers: Vec<String>,
        #[arg(short = 'd', long, help = "Inline request body")]
        body: Option<String>,
        #[arg(long, value_hint = ValueHint::FilePath, help = "Read request body from file")]
        body_file: Option<PathBuf>,
        #[arg(long, help = "Read request body from stdin")]
        stdin: bool,
        #[arg(
            long = "rule",
            help = "Specific rule name(s) to apply (defaults to all enabled rules)"
        )]
        rules: Vec<String>,
        #[arg(long, help = "Execute without applying proxy rules")]
        no_rules: bool,
        #[arg(long, help = "Associate execution with an existing saved request_id")]
        request_id: Option<String>,
    },
    #[command(about = "Parse a cURL command and execute or save it as a Replay request")]
    ImportCurl {
        #[arg(help = "cURL command string (omit when using --file or --stdin)")]
        curl: Option<String>,
        #[arg(short, long, value_hint = ValueHint::FilePath, help = "Read cURL command from file")]
        file: Option<PathBuf>,
        #[arg(long, help = "Read cURL command from stdin")]
        stdin: bool,
        #[arg(long, help = "Save parsed request under this name")]
        save: Option<String>,
        #[arg(long, help = "Optional group_id when saving")]
        group: Option<String>,
        #[arg(long, help = "Execute immediately after parsing")]
        run: bool,
    },
    #[command(about = "Manage saved Replay groups")]
    Group {
        #[command(subcommand)]
        action: ReplayGroupCommands,
    },
    #[command(about = "Manage and run saved Replay requests")]
    Request {
        #[command(subcommand)]
        action: ReplayRequestCommands,
    },
    #[command(about = "Inspect or clear Replay execution history")]
    History {
        #[command(subcommand)]
        action: ReplayHistoryCommands,
    },
    #[command(about = "Show Replay store statistics")]
    Stats,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ReplayGroupCommands {
    #[command(about = "List Replay groups")]
    List,
    #[command(about = "Create a Replay group")]
    Add {
        #[arg(help = "Group name")]
        name: String,
        #[arg(long, help = "Optional parent group ID")]
        parent_id: Option<String>,
    },
    #[command(about = "Rename or update a Replay group")]
    Rename {
        #[arg(help = "Group ID")]
        id: String,
        #[arg(help = "New group name")]
        name: String,
    },
    #[command(about = "Delete a Replay group")]
    Delete {
        #[arg(help = "Group ID")]
        id: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ReplayRequestCommands {
    #[command(about = "List saved Replay requests")]
    List {
        #[arg(long, help = "Filter by group ID")]
        group_id: Option<String>,
        #[arg(long, default_value_t = 100, help = "Maximum items returned")]
        limit: usize,
    },
    #[command(about = "Get a saved Replay request by ID")]
    Get {
        #[arg(help = "Saved request ID")]
        id: String,
    },
    #[command(about = "Save a new Replay request")]
    Save {
        #[arg(help = "Request name")]
        name: String,
        #[arg(help = "HTTP method")]
        method: String,
        #[arg(help = "Target URL")]
        url: String,
        #[arg(
            short = 'H',
            long = "header",
            help = "Header in Name:Value format (repeatable)"
        )]
        headers: Vec<String>,
        #[arg(short = 'd', long, help = "Inline body")]
        body: Option<String>,
        #[arg(long, value_hint = ValueHint::FilePath, help = "Read body from file")]
        body_file: Option<PathBuf>,
        #[arg(long, help = "Optional group ID")]
        group_id: Option<String>,
    },
    #[command(about = "Execute a saved Replay request by ID")]
    Run {
        #[arg(help = "Saved request ID")]
        id: String,
        #[arg(long = "rule", help = "Specific rule name(s) to apply")]
        rules: Vec<String>,
        #[arg(long, help = "Execute without applying proxy rules")]
        no_rules: bool,
    },
    #[command(about = "Delete a saved Replay request")]
    Delete {
        #[arg(help = "Saved request ID")]
        id: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum ReplayHistoryCommands {
    #[command(about = "List Replay execution history")]
    List {
        #[arg(long, help = "Filter by saved request ID")]
        request_id: Option<String>,
        #[arg(long, default_value_t = 50, help = "Maximum history items returned")]
        limit: usize,
    },
    #[command(about = "Delete one Replay history item")]
    Delete {
        #[arg(help = "History entry ID")]
        id: String,
    },
    #[command(about = "Clear Replay execution history")]
    Clear {
        #[arg(long, help = "Optional saved request ID to clear history for")]
        request_id: Option<String>,
    },
}

#[derive(Args, Debug, Clone)]
pub struct WorkersInvocation {
    #[command(flatten)]
    pub common: ToolFormatArgs,
    #[command(subcommand)]
    pub action: WorkersCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum WorkersCommands {
    #[command(about = "List managed worker processes and health snapshots")]
    List,
    #[command(about = "Show execution mode and env var for each worker kind")]
    Modes,
    #[command(
        about = "Show snapshots for one worker kind (im_gateway, remote_invoke, remote_execution, external_cli)"
    )]
    Status {
        #[arg(help = "Worker kind name")]
        kind: String,
    },
    #[command(about = "Start a managed worker kind")]
    Start {
        #[arg(help = "Worker kind name")]
        kind: String,
    },
    #[command(about = "Stop/suspend a managed worker kind")]
    Stop {
        #[arg(help = "Worker kind name")]
        kind: String,
    },
    #[command(about = "Restart a managed worker kind")]
    Restart {
        #[arg(help = "Worker kind name")]
        kind: String,
    },
    #[command(about = "Inspect and manage background worker jobs and artifacts")]
    Jobs {
        #[command(subcommand)]
        action: WorkerJobsCommands,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum WorkerJobsCommands {
    #[command(about = "List recent worker jobs")]
    List {
        #[arg(long, help = "Filter by worker kind")]
        kind: Option<String>,
        #[arg(
            long,
            help = "Filter by status (queued, running, completed, failed, cancelled)"
        )]
        status: Option<String>,
        #[arg(long, default_value_t = 50, help = "Maximum jobs returned")]
        limit: usize,
    },
    #[command(about = "Get full details for a worker job")]
    Get {
        #[arg(help = "Worker job ID")]
        job_id: String,
    },
    #[command(about = "Cancel an active worker job")]
    Cancel {
        #[arg(help = "Worker job ID")]
        job_id: String,
    },
    #[command(about = "List lifecycle events for a worker job")]
    Events {
        #[arg(help = "Worker job ID")]
        job_id: String,
    },
    #[command(about = "List artifacts produced by a worker job")]
    Artifacts {
        #[arg(help = "Worker job ID")]
        job_id: String,
    },
    #[command(about = "Read content from a worker job artifact")]
    Artifact {
        #[arg(help = "Worker job ID")]
        job_id: String,
        #[arg(help = "Artifact ID")]
        artifact_id: String,
        #[arg(long, help = "Byte offset to start reading from")]
        offset: Option<u64>,
        #[arg(long, help = "Maximum bytes to read")]
        limit: Option<u64>,
        #[arg(long, help = "Read last N bytes")]
        tail: Option<u64>,
    },
}

#[derive(Args, Debug, Clone)]
pub struct NotifyInvocation {
    #[command(flatten)]
    pub common: ToolFormatArgs,
    #[command(subcommand)]
    pub action: NotifyCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum NotifyCommands {
    #[command(about = "List notifications and alerts")]
    List {
        #[arg(long = "type", help = "Filter by notification type")]
        notification_type: Option<String>,
        #[arg(long, help = "Filter by status (unread, read, dismissed)")]
        status: Option<String>,
        #[arg(long, default_value_t = 50, help = "Maximum items returned")]
        limit: usize,
        #[arg(long, default_value_t = 0, help = "Pagination offset")]
        offset: usize,
    },
    #[command(about = "Show unread notification count")]
    Unread,
    #[command(about = "Show TLS client trust tracker status and untrusted clients")]
    ClientTrust,
    #[command(about = "Update a notification status (default: read)")]
    Read {
        #[arg(help = "Numeric notification ID")]
        id: i64,
        #[arg(
            long,
            default_value = "read",
            help = "Target status (read, unread, dismissed)"
        )]
        status: String,
        #[arg(long, help = "Optional action_taken note")]
        action_taken: Option<String>,
    },
    #[command(about = "Mark all notifications (or one type) as read")]
    ReadAll {
        #[arg(long = "type", help = "Optional notification type filter")]
        notification_type: Option<String>,
    },
}

#[derive(Args, Debug, Clone)]
pub struct DiagnosticsInvocation {
    #[command(flatten)]
    pub common: ToolFormatArgs,
    #[command(subcommand)]
    pub action: Option<DiagnosticsCommands>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum DiagnosticsCommands {
    #[command(about = "Show all available diagnostics (process resolver + workers)")]
    All,
    #[command(about = "Show process resolver lookup and refresh diagnostics")]
    ProcessResolver,
    #[command(about = "Show isolated worker runtime diagnostics")]
    Workers,
}

#[derive(Subcommand, Debug, Clone)]
pub enum RuleShareEnvCommands {
    #[command(about = "Show whether shared-rule preview environment is active")]
    Status {
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Exit active shared-rule preview environment")]
    Exit {
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum CaTrustProbeCommands {
    #[command(about = "List active mobile/client TLS trust probe sessions")]
    List {
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Create a new TLS trust probe session")]
    Create {
        #[arg(long, help = "Optional session TTL in seconds")]
        ttl_seconds: Option<u64>,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Get details and events for one trust probe session")]
    Get {
        #[arg(help = "Trust probe session ID")]
        session_id: String,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum CaMobileDevicesCommands {
    #[command(about = "List discovered local USB Android/iOS devices and CA trust status")]
    List {
        #[arg(long, help = "Force refresh device discovery")]
        refresh: bool,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Get status of a mobile CA install session")]
    Session {
        #[arg(help = "Install session ID")]
        session_id: String,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum AgentSkillsCommands {
    #[command(about = "List server-managed Agent Skills")]
    List {
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Show one Agent Skill manifest and SKILL.md")]
    Get {
        #[arg(help = "Skill name")]
        name: String,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Create a new Agent Skill from a JSON payload file or SKILL.md")]
    Add {
        #[arg(long, value_hint = ValueHint::FilePath, help = "Path to JSON payload containing {manifest, skill_md, assets?}")]
        payload_file: PathBuf,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Enable, disable, or patch an existing Agent Skill")]
    Update {
        #[arg(help = "Skill name")]
        name: String,
        #[arg(long, help = "Enable or disable the skill (true/false)")]
        enabled: Option<bool>,
        #[arg(long, value_hint = ValueHint::FilePath, help = "Optional replacement SKILL.md file")]
        skill_md_file: Option<PathBuf>,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Delete a server-managed Agent Skill")]
    Delete {
        #[arg(help = "Skill name")]
        name: String,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Validate an Agent Skill JSON payload")]
    Validate {
        #[arg(long, value_hint = ValueHint::FilePath, help = "Path to JSON payload to validate")]
        payload_file: PathBuf,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
    #[command(about = "Run a server-side test invocation for an Agent Skill")]
    Test {
        #[arg(help = "Skill name")]
        name: String,
        #[arg(
            long,
            default_value = "{}",
            help = "JSON input object for the skill test"
        )]
        input: String,
        #[arg(long, help = "Print JSON output")]
        json: bool,
    },
}
