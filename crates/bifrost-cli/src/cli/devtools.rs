use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum, ValueHint};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum DevtoolsFormat {
    #[default]
    Text,
    Json,
    #[value(name = "json-pretty")]
    JsonPretty,
    Ndjson,
}

#[derive(Args, Debug, Clone, Default)]
pub struct DevtoolsGlobalArgs {
    #[arg(
        long = "device",
        global = true,
        value_name = "DEVICE",
        help = "Target saved Client target name, paired Remote Invoke device, or http(s):// Admin URL (local by default)"
    )]
    pub device: Option<String>,
    #[arg(long, global = true, help = "Target page ID or unique prefix")]
    pub page: Option<String>,
    #[arg(
        long,
        global = true,
        help = "Target stable tab_id (survives page reloads)"
    )]
    pub tab: Option<String>,
    #[arg(
        long,
        global = true,
        help = "Select online page whose URL contains this substring"
    )]
    pub url: Option<String>,
    #[arg(
        long,
        global = true,
        help = "Select online page whose origin contains this substring"
    )]
    pub origin: Option<String>,
    #[arg(
        long,
        global = true,
        value_enum,
        default_value_t = DevtoolsFormat::Text,
        help = "Output format: text, json, json-pretty, or ndjson"
    )]
    pub format: DevtoolsFormat,
    #[arg(
        long,
        global = true,
        help = "Request a live scoped snapshot from the page bridge and wait for reply"
    )]
    pub fresh: bool,
    #[arg(
        long,
        global = true,
        default_value = "5s",
        help = "Timeout for eval, fresh refresh, or wait operations (e.g. 500ms, 5s, 1m)"
    )]
    pub timeout: String,
}

#[derive(Args, Debug, Clone)]
pub struct DevtoolsInvocation {
    #[command(flatten)]
    pub global: DevtoolsGlobalArgs,
    #[command(subcommand)]
    pub action: DevtoolsCommands,
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsCommands {
    #[command(about = "Show DevTools broker status, online page counts, and audit stats")]
    Status,
    #[command(about = "Diagnose DevTools readiness (proxy, devtools:// rules, TLS, candidates)")]
    Doctor {
        #[arg(
            long = "target-url",
            help = "Optional URL to verify against enabled devtools:// rules and TLS interception"
        )]
        target_url: Option<String>,
    },
    #[command(about = "List debuggable online pages (or all tracked pages with --all)")]
    Pages {
        #[arg(long, help = "Include Candidate, Stale, and Denied pages")]
        all: bool,
        #[arg(
            long,
            help = "Filter by page state (discoverable, fallback_attached, candidate, stale, denied)"
        )]
        state: Option<String>,
    },
    #[command(about = "Show detailed metadata and summary counters for a single page")]
    Page {
        #[arg(
            help = "Optional page ID, prefix, or tab_id (defaults to global selector / sole online page)"
        )]
        page_id: Option<String>,
    },
    #[command(about = "Inspect or manage devtools:// rules")]
    Rules {
        #[command(subcommand)]
        action: DevtoolsRulesCommands,
    },
    #[command(
        about = "Generate a single-shot diagnostic report for a page (errors, failed requests, storage counts)"
    )]
    Diagnose {
        #[arg(
            long,
            default_value = "5m",
            help = "Time window for recent console/network items (e.g. 5m, 1h, or unix ms)"
        )]
        since: String,
        #[arg(
            long,
            default_value_t = 20,
            help = "Maximum recent console error/warn entries"
        )]
        console_limit: usize,
        #[arg(
            long,
            default_value_t = 20,
            help = "Maximum recent failed/4xx/5xx network entries"
        )]
        network_limit: usize,
        #[arg(
            long,
            help = "Resolve Traffic records for failed network requests to include status/error summaries"
        )]
        with_traffic_errors: bool,
    },
    #[command(about = "Export a scoped snapshot (full, elements, console, network, storage)")]
    Snapshot {
        #[arg(
            long,
            default_value = "full",
            help = "Snapshot scope: full, elements, console, network, or storage"
        )]
        scope: String,
        #[arg(short, long, value_hint = ValueHint::FilePath, help = "Write snapshot JSON to file")]
        output: Option<PathBuf>,
    },
    #[command(about = "Inspect DOM tree, query elements, read styles, highlight, or pick nodes")]
    Dom {
        #[command(subcommand)]
        action: DevtoolsDomCommands,
    },
    #[command(about = "Inspect or tail browser Console messages")]
    Console {
        #[command(subcommand)]
        action: DevtoolsConsoleCommands,
    },
    #[command(
        about = "Inspect page Network events with exact Bifrost Traffic correlation and replay"
    )]
    Network {
        #[command(subcommand)]
        action: DevtoolsNetworkCommands,
    },
    #[command(about = "Inspect and modify Cookies, LocalStorage, and SessionStorage")]
    Storage {
        #[command(subcommand)]
        action: DevtoolsStorageCommands,
    },
    #[command(about = "Evaluate JavaScript in the target page (awaits Promises)")]
    Eval {
        #[arg(help = "JavaScript expression to evaluate")]
        expression: Option<String>,
        #[arg(short, long, value_hint = ValueHint::FilePath, help = "Read JavaScript expression from file")]
        file: Option<PathBuf>,
        #[arg(long, help = "Read JavaScript expression from stdin")]
        stdin: bool,
        #[arg(long, help = "Parse object description as JSON when possible")]
        json: bool,
        #[arg(
            long,
            default_value_t = 16384,
            help = "Maximum serialized result characters (64..=262144)"
        )]
        max_chars: usize,
        #[arg(
            long,
            help = "Optional caller identifier recorded in evaluate audit log"
        )]
        caller: Option<String>,
    },
    #[command(about = "List Runtime.evaluate audit records")]
    Audit {
        #[arg(long, default_value_t = 50, help = "Maximum audit entries to return")]
        limit: usize,
        #[arg(
            long,
            help = "Only include entries at or after this duration ago or unix ms (e.g. 1h)"
        )]
        since: Option<String>,
        #[arg(long, help = "Only include entries rejected by evaluate_allowlist")]
        rejected_only: bool,
    },
    #[command(
        about = "Block until a page, console, network, or DOM condition is satisfied (exit 124 on timeout)"
    )]
    Wait {
        #[command(subcommand)]
        action: DevtoolsWaitCommands,
    },
    #[command(about = "Stream live page events as NDJSON over the DevTools session WebSocket")]
    Watch {
        #[arg(
            long,
            default_value = "console,network,node_selected,disconnect",
            help = "Comma-separated event types: snapshot,console,network,node_selected,disconnect"
        )]
        events: String,
        #[arg(long, help = "Filter console events by comma-separated levels")]
        level: Option<String>,
        #[arg(
            long = "match-url",
            help = "Filter network events whose URL contains this substring"
        )]
        match_url: Option<String>,
        #[arg(
            long,
            default_value = "60s",
            help = "Maximum watch duration (e.g. 30s, 2m)"
        )]
        duration: String,
        #[arg(long, default_value_t = 200, help = "Maximum events before exiting")]
        max_events: usize,
    },
    #[command(about = "Interact with the Bifrost CDP compatibility layer")]
    Cdp {
        #[command(subcommand)]
        action: DevtoolsCdpCommands,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsRulesCommands {
    #[command(about = "List rules that contain devtools:// directives")]
    List,
    #[command(about = "Check whether a URL matches an enabled devtools:// rule")]
    Check {
        #[arg(help = "Target URL to test (e.g. https://example.com/app)")]
        target_url: String,
    },
    #[command(about = "Add or enable a devtools:// rule for a host/URL pattern")]
    Enable {
        #[arg(help = "Match pattern (e.g. *.example.com or localhost:3000)")]
        pattern: String,
        #[arg(
            long,
            default_value = "devtools-cli",
            help = "Rule file name to update or create"
        )]
        rule: String,
        #[arg(long, help = "Optional mode override: read or control")]
        mode: Option<String>,
        #[arg(
            long = "allowlist",
            help = "Optional regex expression added to evaluate_allowlist (repeatable)"
        )]
        allowlist: Vec<String>,
    },
    #[command(about = "Remove a devtools:// pattern from a rule file")]
    Disable {
        #[arg(help = "Match pattern to remove")]
        pattern: String,
        #[arg(
            long,
            default_value = "devtools-cli",
            help = "Rule file name to update"
        )]
        rule: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsDomCommands {
    #[command(about = "Render a bounded DOM tree with nodeIds")]
    Tree {
        #[arg(long, help = "Start from this specific nodeId")]
        node_id: Option<u64>,
        #[arg(
            long,
            help = "Start from the first cached node matching simple selector (#id, .class, tag)"
        )]
        selector: Option<String>,
        #[arg(long, default_value_t = 4, help = "Maximum tree depth")]
        max_depth: usize,
        #[arg(long, default_value_t = 120, help = "Maximum nodes emitted")]
        max_nodes: usize,
        #[arg(
            long,
            default_value_t = 80,
            help = "Maximum characters per attribute value"
        )]
        max_attr_chars: usize,
        #[arg(long, help = "Include non-empty text node previews")]
        include_text: bool,
    },
    #[command(about = "Query live DOM elements via native read-only bridge command")]
    Query {
        #[arg(help = "CSS selector (e.g. button.primary, #app, [data-testid])")]
        selector: String,
        #[arg(
            long,
            help = "Filter matched elements whose textContent contains this substring"
        )]
        text: Option<String>,
        #[arg(
            long,
            default_value_t = 20,
            help = "Maximum matched elements to return"
        )]
        limit: usize,
        #[arg(long, help = "Include bounding client rect and visibility")]
        include_rect: bool,
        #[arg(long, help = "Omit element attributes map")]
        no_attrs: bool,
        #[arg(
            long,
            default_value_t = 240,
            help = "Maximum text characters per element"
        )]
        max_chars: usize,
    },
    #[command(about = "Inspect a single DOM element by nodeId or CSS selector")]
    Get {
        #[arg(help = "Numeric nodeId or CSS selector")]
        target: String,
        #[arg(long, help = "Include outerHTML preview")]
        outer_html: bool,
        #[arg(long, default_value_t = 4000, help = "Maximum text/HTML characters")]
        max_chars: usize,
    },
    #[command(about = "Export sanitized page HTML or element outerHTML")]
    Html {
        #[arg(long, help = "Optional CSS selector to extract via live dom.get")]
        selector: Option<String>,
        #[arg(long, default_value_t = 20000, help = "Maximum characters to output")]
        max_chars: usize,
        #[arg(short, long, value_hint = ValueHint::FilePath, help = "Write HTML to file")]
        output: Option<PathBuf>,
    },
    #[command(about = "Read computed CSS styles and bounding box for a node")]
    Styles {
        #[arg(help = "Numeric nodeId or CSS selector")]
        target: String,
        #[arg(
            long,
            value_delimiter = ',',
            help = "Comma-separated CSS property names"
        )]
        props: Vec<String>,
        #[arg(long, help = "Return all computed CSS properties")]
        all: bool,
    },
    #[command(about = "Highlight an element in the target page")]
    Highlight {
        #[arg(help = "Numeric nodeId or CSS selector")]
        target: String,
    },
    #[command(about = "Hide the active highlight overlay in the target page")]
    HideHighlight,
    #[command(
        about = "Enter element picker mode in the target page (pass --wait to receive picked node)"
    )]
    Inspect {
        #[arg(
            long,
            help = "Block until the user clicks an element in the target page"
        )]
        wait: bool,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsConsoleCommands {
    #[command(about = "List cached or fresh Console messages")]
    List {
        #[arg(long, help = "Comma-separated levels: error,warn,log,info,debug")]
        level: Option<String>,
        #[arg(
            long,
            help = "Only include messages at or after duration ago or unix ms (e.g. 5m)"
        )]
        since: Option<String>,
        #[arg(long, help = "Filter messages whose text contains this substring")]
        contains: Option<String>,
        #[arg(long, default_value_t = 50, help = "Maximum messages returned")]
        limit: usize,
        #[arg(long, help = "Offset cursor into filtered results")]
        cursor: Option<usize>,
        #[arg(long, help = "Include structured console args")]
        include_args: bool,
        #[arg(long, help = "Include raw console payload when present")]
        raw: bool,
    },
    #[command(about = "Shortcut for listing Console error and warn messages")]
    Errors {
        #[arg(
            long,
            help = "Only include messages at or after duration ago or unix ms (e.g. 5m)"
        )]
        since: Option<String>,
        #[arg(long, default_value_t = 50, help = "Maximum messages returned")]
        limit: usize,
        #[arg(long, help = "Include structured console args")]
        include_args: bool,
    },
    #[command(about = "Stream live Console messages as NDJSON")]
    Tail {
        #[arg(long, help = "Comma-separated levels: error,warn,log,info,debug")]
        level: Option<String>,
        #[arg(long, help = "Filter messages containing this substring")]
        contains: Option<String>,
        #[arg(long, default_value = "30s", help = "Maximum tail duration")]
        duration: String,
        #[arg(long, default_value_t = 100, help = "Maximum events before exiting")]
        max_events: usize,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsNetworkCommands {
    #[command(about = "List page Network events")]
    List {
        #[arg(long, help = "Filter by HTTP method (e.g. GET, POST)")]
        method: Option<String>,
        #[arg(long, help = "Filter by status (e.g. 200, 4xx, 5xx, failed)")]
        status: Option<String>,
        #[arg(
            long = "type",
            help = "Filter by comma-separated resource types (e.g. fetch,xhr,script)"
        )]
        resource_type: Option<String>,
        #[arg(
            long = "match-url",
            help = "Filter requests whose URL contains this substring"
        )]
        match_url: Option<String>,
        #[arg(long, help = "Filter by from_cache true/false")]
        cached: Option<bool>,
        #[arg(long, help = "Only include requests carrying a client_req_id")]
        only_mapped: bool,
        #[arg(long, default_value_t = 50, help = "Maximum events returned")]
        limit: usize,
    },
    #[command(
        about = "Get details for a Network event and optionally merge full Bifrost Traffic record"
    )]
    Get {
        #[arg(help = "client_req_id or 1-based index from `devtools network list`")]
        id: String,
        #[arg(
            long,
            help = "Resolve client_req_id -> traffic_id and merge Traffic metadata"
        )]
        with_traffic: bool,
        #[arg(long, help = "Include Traffic request body (implies --with-traffic)")]
        include_req_body: bool,
        #[arg(long, help = "Include Traffic response body (implies --with-traffic)")]
        include_res_body: bool,
        #[arg(
            long,
            default_value_t = 16384,
            help = "Maximum characters per included body"
        )]
        max_body_bytes: usize,
        #[arg(
            long,
            default_value_t = 3000,
            help = "Maximum milliseconds to retry Traffic DB flush lookup"
        )]
        retry_ms: u64,
    },
    #[command(about = "Stream live page Network events as NDJSON")]
    Tail {
        #[arg(
            long = "match-url",
            help = "Filter requests whose URL contains this substring"
        )]
        match_url: Option<String>,
        #[arg(long, help = "Filter by status (e.g. 4xx, 5xx, failed)")]
        status: Option<String>,
        #[arg(long, help = "Filter by HTTP method")]
        method: Option<String>,
        #[arg(
            long,
            help = "Resolve traffic_id for each event carrying client_req_id"
        )]
        with_traffic: bool,
        #[arg(long, default_value = "30s", help = "Maximum tail duration")]
        duration: String,
        #[arg(long, default_value_t = 100, help = "Maximum events before exiting")]
        max_events: usize,
    },
    #[command(about = "Replay a page Network event via Bifrost Traffic replay")]
    Replay {
        #[arg(help = "client_req_id or 1-based index from `devtools network list`")]
        id: String,
        #[arg(
            long = "header",
            help = "Override/add header in Name:Value format (repeatable)"
        )]
        headers: Vec<String>,
        #[arg(long, help = "Override HTTP method")]
        method: Option<String>,
        #[arg(long = "target-url", help = "Override target URL")]
        target_url: Option<String>,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsStorageCommands {
    #[command(
        about = "List Cookies, LocalStorage, and SessionStorage entries (plaintext values by default)"
    )]
    List {
        #[arg(
            long,
            default_value = "all",
            help = "Storage area: cookies, local, session, or all"
        )]
        area: String,
        #[arg(long, help = "Only include keys starting with this prefix")]
        key_prefix: Option<String>,
        #[arg(long, help = "Filter by substring in key or value")]
        contains: Option<String>,
        #[arg(
            long,
            help = "Output plaintext values (enabled by default; retained for compatibility)"
        )]
        show_values: bool,
        #[arg(
            long,
            help = "Mask cookies and sensitive key values instead of outputting plaintext"
        )]
        redact: bool,
        #[arg(long, default_value_t = 100, help = "Maximum entries per area")]
        limit: usize,
    },
    #[command(about = "Read a single storage entry (plaintext value by default)")]
    Get {
        #[arg(long, help = "Storage area: cookies, local, or session")]
        area: String,
        #[arg(help = "Storage key name")]
        key: String,
        #[arg(
            long,
            help = "Output plaintext value (enabled by default; retained for compatibility)"
        )]
        show_values: bool,
        #[arg(
            long,
            help = "Mask cookies and sensitive key values instead of outputting plaintext"
        )]
        redact: bool,
    },
    #[command(about = "Set a Cookie, LocalStorage, or SessionStorage entry in the target page")]
    Set {
        #[arg(long, help = "Storage area: cookies, local, or session")]
        area: String,
        #[arg(help = "Storage key name")]
        key: String,
        #[arg(help = "Storage value (omit if using --value-file or --stdin)")]
        value: Option<String>,
        #[arg(long, value_hint = ValueHint::FilePath, help = "Read storage value from file")]
        value_file: Option<PathBuf>,
        #[arg(long, help = "Read storage value from stdin")]
        stdin: bool,
    },
    #[command(about = "Delete a Cookie, LocalStorage, or SessionStorage entry in the target page")]
    Delete {
        #[arg(long, help = "Storage area: cookies, local, or session")]
        area: String,
        #[arg(help = "Storage key name")]
        key: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsWaitCommands {
    #[command(about = "Wait until a matching page connects to the DevTools bridge")]
    Page,
    #[command(about = "Wait until a matching Console message is emitted")]
    Console {
        #[arg(long, help = "Comma-separated levels: error,warn,log,info,debug")]
        level: Option<String>,
        #[arg(long, help = "Match messages containing this substring")]
        contains: Option<String>,
        #[arg(long, help = "Match messages matching this regular expression")]
        regex: Option<String>,
    },
    #[command(about = "Wait until a matching Network event is observed")]
    Network {
        #[arg(
            long = "match-url",
            help = "Match requests whose URL contains this substring"
        )]
        match_url: Option<String>,
        #[arg(long, help = "Match HTTP method")]
        method: Option<String>,
        #[arg(long, help = "Match status (e.g. 200, 4xx, 5xx, failed)")]
        status: Option<String>,
        #[arg(long, help = "Resolve and attach matching Traffic metadata")]
        with_traffic: bool,
    },
    #[command(about = "Wait until a DOM selector satisfies present, absent, or visible")]
    Dom {
        #[arg(long, help = "CSS selector to poll via native read-only dom.query")]
        selector: String,
        #[arg(
            long,
            help = "Require matched element textContent to contain this substring"
        )]
        text: Option<String>,
        #[arg(
            long,
            default_value = "present",
            help = "Target state: present, absent, or visible"
        )]
        state: String,
        #[arg(long, default_value = "250ms", help = "Poll interval (e.g. 200ms, 1s)")]
        interval: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
pub enum DevtoolsCdpCommands {
    #[command(about = "List CDP compatibility targets and WebSocket debugger URLs")]
    List,
    #[command(about = "Invoke a single CDP method over the target page's CDP WebSocket")]
    Call {
        #[arg(
            help = "CDP method name (e.g. Runtime.evaluate, DOM.getDocument, CSS.getComputedStyleForNode)"
        )]
        method: String,
        #[arg(long, default_value = "{}", help = "JSON object of CDP method params")]
        params: String,
    },
}
