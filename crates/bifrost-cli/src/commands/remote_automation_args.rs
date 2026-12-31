use clap::{Args, Subcommand};

#[derive(Args, Clone, Debug, Default)]
pub struct RemoteSetupArgs {
    /// Reinstall and launch the macOS helper, then request only its missing permissions
    #[arg(long)]
    pub open: bool,
    /// Attach to an already-open browser or launch with the user's default profile
    #[arg(long)]
    pub launch_browser: bool,
    /// Extract Bifrost built-in MV3 browser extension to ~/.bifrost/browser-extension and register Native Messaging Host
    #[arg(long)]
    pub install_extension: bool,
    /// Enable transparent Codex Chrome/Edge extension protocol compatibility bridge (coexists with Codex)
    #[arg(long)]
    pub enable_codex_compat: bool,
    /// Restore original Codex Chrome/Edge Native Messaging Host manifest from backup
    #[arg(long)]
    pub restore_codex_host: bool,
    /// Ensure a protocol-compatible macOS Bifrost Computer Use.app TCC & overlay helper bundle is installed (reuses compatible bundle)
    #[arg(long)]
    pub install_helper: bool,
    /// Force reinstall and re-sign Bifrost Computer Use.app even when an existing helper is protocol-compatible
    #[arg(long)]
    pub force_reinstall_helper: bool,
    /// Launch the installed macOS Bifrost Computer Use.app helper bundle (auto-installs if missing or protocol-incompatible)
    #[arg(long)]
    pub launch_helper: bool,
    /// Auto-detect local coding agents (Codex, TraeX, TRAE IDE, Claude Code, Cursor, OpenCode) and register the Bifrost MCP server
    #[arg(long, conflicts_with = "uninstall_agents")]
    pub install_agents: bool,
    /// Remove the Bifrost MCP server entry from detected local coding agents
    #[arg(long, conflicts_with = "install_agents")]
    pub uninstall_agents: bool,
    /// MCP tool exposure mode when used with --install-agents (repl | full)
    #[arg(long, default_value = "repl", value_parser = ["repl", "full"])]
    pub agent_mode: String,
    /// Dismiss future startup automation onboarding prompts
    #[arg(long)]
    pub dismiss: bool,
    /// Re-enable startup automation onboarding prompts
    #[arg(long)]
    pub reset_onboarding: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Debug)]
pub struct InstallMcpArgs {
    /// Target local coding agent(s), comma-separated or repeatable: codex, traex, trae, trae-cn, claude-code, cursor, opencode, all (default: auto-detect installed agents)
    #[arg(long, value_delimiter = ',')]
    pub agent: Vec<String>,
    /// MCP tool exposure mode to register: 'repl' (lean 8-tool schema, default) or 'full'
    #[arg(long, default_value = "repl", value_parser = ["repl", "full"])]
    pub mode: String,
    /// Remove the Bifrost MCP server entry instead of registering it
    #[arg(long)]
    pub uninstall: bool,
    /// Preview planned config changes without writing any files
    #[arg(long)]
    pub dry_run: bool,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

impl Default for InstallMcpArgs {
    fn default() -> Self {
        Self {
            agent: Vec::new(),
            mode: "repl".to_string(),
            uninstall: false,
            dry_run: false,
            json: false,
        }
    }
}

#[derive(Args, Clone, Debug)]
pub struct LocalComputerArgs {
    /// Target a paired remote device (name or client ID prefix; aliases: --target, --client-id)
    #[arg(
        long = "device",
        alias = "target",
        alias = "client-id",
        value_name = "DEVICE",
        conflicts_with = "local"
    )]
    pub target: Option<String>,
    /// Execute against the default paired remote device over Relay instead of locally
    #[arg(long, conflicts_with = "local")]
    pub remote: bool,
    /// Execute against the local machine (default for top-level `bifrost computer`)
    #[arg(long, hide = true)]
    pub local: bool,
    #[command(subcommand)]
    pub action: RemoteComputerAction,
}

#[derive(Args, Clone, Debug)]
pub struct LocalBrowserArgs {
    /// Optional explicit CDP HTTP endpoint (e.g. http://127.0.0.1:9222)
    #[arg(long)]
    pub endpoint: Option<String>,
    /// Target a paired remote device (name or client ID prefix; aliases: --target, --client-id)
    #[arg(
        long = "device",
        alias = "target",
        alias = "client-id",
        value_name = "DEVICE",
        conflicts_with = "local"
    )]
    pub target: Option<String>,
    /// Execute against the default paired remote device over Relay instead of locally
    #[arg(long, conflicts_with = "local")]
    pub remote: bool,
    /// Execute against the local machine (default for top-level `bifrost browser`)
    #[arg(long, hide = true)]
    pub local: bool,
    #[command(subcommand)]
    pub action: RemoteBrowserAction,
}

#[derive(Args, Clone, Debug)]
pub struct LocalReplArgs {
    /// Target a paired remote device (name or client ID prefix; aliases: --target, --client-id)
    #[arg(
        long = "device",
        alias = "target",
        alias = "client-id",
        value_name = "DEVICE",
        conflicts_with = "local"
    )]
    pub target: Option<String>,
    /// Execute against the default paired remote device over Relay instead of locally
    #[arg(long, conflicts_with = "local")]
    pub remote: bool,
    /// Execute against the local machine (default for top-level `bifrost repl`)
    #[arg(long, hide = true)]
    pub local: bool,
    /// Inline JavaScript code to evaluate in the persistent REPL session
    #[arg(long, conflicts_with = "file")]
    pub code: Option<String>,
    /// Path to a JavaScript file to evaluate in the persistent REPL session
    #[arg(long, conflicts_with = "code")]
    pub file: Option<std::path::PathBuf>,
    /// Persistent REPL session identifier
    #[arg(long, default_value = "default")]
    pub session: String,
    /// Reset the persistent session VM before evaluating
    #[arg(long)]
    pub reset: bool,
    /// Close and release the persistent REPL session
    #[arg(long)]
    pub close: bool,
    /// Execution timeout in milliseconds
    #[arg(long, default_value_t = 30_000)]
    pub timeout_ms: u64,
    /// Return on-demand API documentation instead of evaluating code
    #[arg(long, value_parser = ["all", "computer", "browser", "examples"])]
    pub docs: Option<String>,
    /// Include inline API docs alongside eval output
    #[arg(long)]
    pub include_docs: bool,
    /// Optional explicit CDP HTTP endpoint override (e.g. http://127.0.0.1:9222)
    #[arg(long)]
    pub endpoint: Option<String>,
}

impl From<&LocalReplArgs> for RemoteReplArgs {
    fn from(args: &LocalReplArgs) -> Self {
        Self {
            local: !args.remote && args.target.is_none(),
            code: args.code.clone(),
            file: args.file.clone(),
            session: args.session.clone(),
            reset: args.reset,
            close: args.close,
            timeout_ms: args.timeout_ms,
            docs: args.docs.clone(),
            include_docs: args.include_docs,
            endpoint: args.endpoint.clone(),
        }
    }
}

#[derive(Args, Clone, Debug)]
pub struct RemoteReplArgs {
    /// Execute against the local machine instead of a connected remote target
    #[arg(long)]
    pub local: bool,
    /// Inline JavaScript code to evaluate in the persistent REPL session
    #[arg(long, conflicts_with = "file")]
    pub code: Option<String>,
    /// Path to a JavaScript file to evaluate in the persistent REPL session
    #[arg(long, conflicts_with = "code")]
    pub file: Option<std::path::PathBuf>,
    /// Persistent REPL session identifier
    #[arg(long, default_value = "default")]
    pub session: String,
    /// Reset the persistent session VM before evaluating
    #[arg(long)]
    pub reset: bool,
    /// Close and release the persistent REPL session
    #[arg(long)]
    pub close: bool,
    /// Execution timeout in milliseconds
    #[arg(long, default_value_t = 30_000)]
    pub timeout_ms: u64,
    /// Return on-demand API documentation instead of evaluating code
    #[arg(long, value_parser = ["all", "computer", "browser", "examples"])]
    pub docs: Option<String>,
    /// Include inline API docs alongside eval output
    #[arg(long)]
    pub include_docs: bool,
    /// Optional explicit CDP HTTP endpoint override (e.g. http://127.0.0.1:9222)
    #[arg(long)]
    pub endpoint: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct RemoteBrowserHostArgs {
    /// Run in transparent Codex Chrome extension protocol compatibility mode
    #[arg(long)]
    pub codex_compat: bool,
    /// Explicit Bifrost data directory path
    #[arg(long)]
    pub data_dir: Option<std::path::PathBuf>,
}

#[derive(Args, Clone, Debug)]
pub struct RemoteDoctorArgs {
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Debug)]
pub struct RemoteComputerArgs {
    /// Execute against the local machine instead of a connected remote target
    #[arg(long)]
    pub local: bool,
    #[command(subcommand)]
    pub action: RemoteComputerAction,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerStateArgs {
    #[arg(long)]
    pub app: Option<String>,
    #[arg(long)]
    pub pid: Option<u32>,
    #[arg(long)]
    pub disable_diff: bool,
    #[arg(long)]
    pub include_screenshot: bool,
    #[arg(long)]
    pub window_id: Option<u64>,
    /// Filter AX nodes matching query substring
    #[arg(long)]
    pub query: Option<String>,
    /// Maximum AX traversal depth
    #[arg(long)]
    pub max_depth: Option<usize>,
    /// Maximum AX nodes to capture
    #[arg(long)]
    pub max_nodes: Option<usize>,
    /// Include extracted full document text from text/web areas when available
    #[arg(long)]
    pub include_document_text: bool,
    /// Include structured `snapshot` element array even when `is_diff` is true
    #[arg(long)]
    pub include_snapshot: bool,
    /// Include collapsed top-level AXMenuBar subtrees (skipped by default to cut AX noise)
    #[arg(long)]
    pub include_menu_bar: bool,
    /// Return only interactive controls while preserving original 1-based element indices
    #[arg(long)]
    pub interactive_only: bool,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerScreenshotArgs {
    /// Capture a specific window ID (from `bifrost computer windows`)
    #[arg(long)]
    pub window_id: Option<u64>,
    /// Resolve and capture the primary on-screen window of this app (name or bundle ID)
    #[arg(long)]
    pub app: Option<String>,
    /// 1-based display index from `bifrost computer status` (e.g. 1 for main display)
    #[arg(long)]
    pub display_index: Option<usize>,
    /// Capture all connected displays into a stitched virtual desktop screenshot
    #[arg(long)]
    pub all_displays: bool,
    /// Output image format: jpeg (default) or png (auto-inferred as png when --output ends with .png)
    #[arg(long, value_parser = ["jpeg", "jpg", "png"])]
    pub format: Option<String>,
    /// Crop captured screenshot to a logical screen region: x,y,width,height
    #[arg(long, allow_hyphen_values = true)]
    pub region: Option<String>,
    /// Override maximum output image width in pixels (default: 1920 single display, up to 3840 for --all-displays)
    #[arg(long)]
    pub max_width: Option<u32>,
    /// Write decoded image bytes to file path and omit raw data_base64 from stdout JSON
    #[arg(long)]
    pub output: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerClickArgs {
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub x: Option<f64>,
    #[arg(long)]
    pub y: Option<f64>,
    #[arg(long, default_value = "left")]
    pub button: String,
    #[arg(long, default_value_t = 1)]
    pub click_count: u32,
    #[arg(long)]
    pub app: Option<String>,
    /// Coordinate space: logical | image
    #[arg(long, value_parser = ["logical", "image"])]
    pub coordinate_space: Option<String>,
    /// Optional snapshot_id from `state` to guard against stale element indices
    #[arg(long)]
    pub snapshot_id: Option<String>,
    /// Prefer native AXPress before falling back to pointer click (default: true; positive counterpart to --no-ax-press)
    #[arg(long, conflicts_with = "no_ax_press")]
    pub prefer_ax: Option<bool>,
    /// Disable native AXPress preference and force pointer click
    #[arg(long)]
    pub no_ax_press: bool,
    /// Modifier keys to hold while clicking (repeatable, e.g. --modifiers Super --modifiers Shift)
    #[arg(long)]
    pub modifiers: Vec<String>,
    /// Hold duration in milliseconds before releasing the mouse button
    #[arg(long)]
    pub duration_ms: Option<u64>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerMouseMoveArgs {
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long, allow_hyphen_values = true)]
    pub x: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub y: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub dx: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub dy: Option<f64>,
    #[arg(long)]
    pub relative: bool,
    /// Coordinate space: logical | image
    #[arg(long, value_parser = ["logical", "image"])]
    pub coordinate_space: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerWindowManageArgs {
    #[arg(long)]
    pub window_id: Option<u64>,
    #[arg(long)]
    pub app: Option<String>,
    #[arg(long)]
    pub focus: bool,
    #[arg(long, allow_hyphen_values = true)]
    pub x: Option<f64>,
    #[arg(long, allow_hyphen_values = true)]
    pub y: Option<f64>,
    #[arg(long)]
    pub width: Option<f64>,
    #[arg(long)]
    pub height: Option<f64>,
    /// Window lifecycle action: minimize | fullscreen | close
    #[arg(long, value_parser = ["minimize", "fullscreen", "close"])]
    pub action: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerApproveAppArgs {
    pub app: String,
    /// Approval persistence mode: session | always
    #[arg(long, default_value = "session", value_parser = ["session", "always"])]
    pub mode: String,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerSetValueArgs {
    #[arg(long)]
    pub element_index: usize,
    #[arg(long, allow_hyphen_values = true)]
    pub value: String,
    #[arg(long)]
    pub app: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerPerformActionArgs {
    #[arg(long)]
    pub element_index: usize,
    #[arg(long)]
    pub action: String,
    #[arg(long)]
    pub app: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerSecondaryActionArgs {
    #[arg(long)]
    pub element_index: usize,
    #[arg(long)]
    pub action: Option<String>,
    #[arg(long)]
    pub app: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerSelectTextArgs {
    #[arg(long)]
    pub element_index: usize,
    #[arg(long, allow_hyphen_values = true)]
    pub text: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub prefix: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub suffix: Option<String>,
    #[arg(long)]
    pub start: Option<usize>,
    #[arg(long)]
    pub length: Option<usize>,
    /// Selection mode: select | cursor_before | cursor_after
    #[arg(long, value_parser = ["select", "cursor_before", "cursor_after"])]
    pub selection_type: Option<String>,
    #[arg(long)]
    pub app: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerPressKeyArgs {
    pub key: String,
    #[arg(long)]
    pub app: Option<String>,
    #[arg(long)]
    pub duration_ms: Option<u64>,
    #[arg(long, value_parser = ["press", "down", "up"])]
    pub action: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerScrollArgs {
    #[arg(long, default_value = "down")]
    pub direction: String,
    #[arg(long, default_value_t = 5)]
    pub amount: i32,
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub x: Option<f64>,
    #[arg(long)]
    pub y: Option<f64>,
    /// Scroll unit: line | pixel | page
    #[arg(long, value_parser = ["line", "pixel", "page"])]
    pub unit: Option<String>,
    /// Number of pages to scroll when using page unit
    #[arg(long)]
    pub pages: Option<f64>,
    /// Coordinate space for --x/--y: logical | image
    #[arg(long, value_parser = ["logical", "image"])]
    pub coordinate_space: Option<String>,
    /// Target application name or bundle ID
    #[arg(long)]
    pub app: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerDragArgs {
    #[arg(long)]
    pub from_x: f64,
    #[arg(long)]
    pub from_y: f64,
    #[arg(long)]
    pub to_x: f64,
    #[arg(long)]
    pub to_y: f64,
    #[arg(long)]
    pub steps: Option<u32>,
    #[arg(long)]
    pub duration_ms: Option<u64>,
    #[arg(long, value_parser = ["logical", "image"])]
    pub coordinate_space: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerDragPointArgs {
    #[arg(long, allow_hyphen_values = true)]
    pub x: f64,
    #[arg(long, allow_hyphen_values = true)]
    pub y: f64,
    /// Coordinate space: logical | image
    #[arg(long, value_parser = ["logical", "image"])]
    pub coordinate_space: Option<String>,
    /// Modifier keys to hold (repeatable, e.g. --modifiers Super --modifiers Shift)
    #[arg(long)]
    pub modifiers: Vec<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerDragMoveArgs {
    #[arg(long, allow_hyphen_values = true)]
    pub x: f64,
    #[arg(long, allow_hyphen_values = true)]
    pub y: f64,
    #[arg(long)]
    pub steps: Option<u32>,
    #[arg(long)]
    pub duration_ms: Option<u64>,
    /// Coordinate space: logical | image
    #[arg(long, value_parser = ["logical", "image"])]
    pub coordinate_space: Option<String>,
    /// Modifier keys to hold (repeatable, e.g. --modifiers Super --modifiers Shift)
    #[arg(long)]
    pub modifiers: Vec<String>,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerClipboardSetArgs {
    pub text: String,
    #[arg(long)]
    pub html: Option<String>,
    #[arg(long)]
    pub markdown: Option<String>,
}

fn validate_batch_steps_arg(raw: &str) -> std::result::Result<String, String> {
    let parsed: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("invalid --steps JSON: {e}"))?;
    if !parsed.is_array() {
        return Err("--steps must be a JSON array of step objects".to_string());
    }
    Ok(raw.to_string())
}

#[derive(Args, Clone, Debug)]
pub struct AutomationBatchArgs {
    /// JSON array of step objects, e.g. '[{"command":"status","args":{}}]'
    #[arg(long, value_parser = validate_batch_steps_arg)]
    pub steps: String,
    /// Stop executing remaining steps on the first error (default: true)
    #[arg(
        long,
        default_value_t = true,
        default_missing_value = "true",
        num_args = 0..=1,
        action = clap::ArgAction::Set,
        conflicts_with = "continue_on_error"
    )]
    pub stop_on_error: bool,
    /// Continue executing remaining steps even if a step fails
    #[arg(long)]
    pub continue_on_error: bool,
}

#[derive(Args, Clone, Debug)]
pub struct ComputerPasteArgs {
    pub text: String,
    #[arg(long)]
    pub app: Option<String>,
    #[arg(long)]
    pub html: Option<String>,
    #[arg(long)]
    pub markdown: Option<String>,
}

#[derive(Subcommand, Clone, Debug)]
pub enum RemoteComputerAction {
    /// Check Computer Use readiness, OS permissions, and abort status
    Status {
        /// Include verbose diagnostics (full permission guidance, local agents, helper details)
        #[arg(long)]
        verbose: bool,
    },
    /// List visible (and optionally installed) desktop applications
    Apps {
        /// Include installed applications in addition to running apps
        #[arg(long)]
        include_installed: bool,
    },
    /// List open desktop windows
    Windows {
        #[arg(long)]
        app: Option<String>,
    },
    /// Capture structured Accessibility (AX) tree (with diff) and optional screenshot
    State(Box<ComputerStateArgs>),
    /// Capture desktop, app, or window screenshot (JPEG by default; PNG via --format png or --output *.png)
    Screenshot(Box<ComputerScreenshotArgs>),
    /// Bring a desktop application to the foreground
    Activate { app: String },
    /// Launch a desktop application by name or bundle ID
    LaunchApp { app: String },
    /// Move the mouse cursor to an element, coordinate, or relative offset
    MouseMove(Box<ComputerMouseMoveArgs>),
    /// Focus, move, resize, minimize, fullscreen, or close a desktop window
    WindowManage(Box<ComputerWindowManageArgs>),
    /// Click an AX element index or screen coordinate
    Click(Box<ComputerClickArgs>),
    /// Set the AXValue of a desktop element by element index
    SetValue(Box<ComputerSetValueArgs>),
    /// Invoke a native Accessibility action (e.g. AXPress, AXShowMenu, AXConfirm)
    PerformAction(Box<ComputerPerformActionArgs>),
    /// Invoke a secondary Accessibility action on an element
    PerformSecondaryAction(Box<ComputerSecondaryActionArgs>),
    /// Select a text range inside an AX element
    SelectText(Box<ComputerSelectTextArgs>),
    /// Type text at current focus
    TypeText {
        text: String,
        #[arg(long)]
        app: Option<String>,
    },
    /// Press, hold, or release a key chord (e.g. Return, Super+c, Ctrl+Shift+p)
    PressKey(Box<ComputerPressKeyArgs>),
    /// Press and hold a key down without releasing it
    KeyDown {
        key: String,
        #[arg(long)]
        app: Option<String>,
    },
    /// Release a previously held key
    KeyUp {
        key: String,
        #[arg(long)]
        app: Option<String>,
    },
    /// Scroll at element index or coordinates
    Scroll(Box<ComputerScrollArgs>),
    /// Drag from one coordinate to another
    Drag(Box<ComputerDragArgs>),
    /// Begin a staged mouse drag (press and hold at start coordinate)
    DragStart(Box<ComputerDragPointArgs>),
    /// Continue an active staged mouse drag toward a coordinate
    DragMove(Box<ComputerDragMoveArgs>),
    /// Finish an active staged mouse drag (release at target coordinate)
    DragEnd(Box<ComputerDragPointArgs>),
    /// Read current desktop clipboard contents
    ClipboardGet,
    /// Write plain text (and optional HTML/Markdown) to the desktop clipboard
    ClipboardSet(Box<ComputerClipboardSetArgs>),
    /// Paste text/HTML/Markdown into focus while preserving the previous clipboard
    Paste(Box<ComputerPasteArgs>),
    /// Execute multiple Computer Use steps sequentially in one request
    Batch(Box<AutomationBatchArgs>),
    /// Approve an application name or bundle ID (session or always)
    ApproveApp(Box<ComputerApproveAppArgs>),
    /// Deny an application name or bundle ID
    DenyApp { app: String },
    /// Clear a previously saved or session approval/denial for an application
    ClearAppApproval { app: String },
    /// Trigger or reset the emergency automation kill-switch
    Abort {
        #[arg(long)]
        reset: bool,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Args, Clone, Debug)]
pub struct RemoteBrowserArgs {
    /// Execute against the local machine instead of a connected remote target
    #[arg(long)]
    pub local: bool,
    /// Optional explicit CDP HTTP endpoint (e.g. http://127.0.0.1:9222)
    #[arg(long)]
    pub endpoint: Option<String>,
    #[command(subcommand)]
    pub action: RemoteBrowserAction,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserNavigateArgs {
    pub url: String,
    #[arg(long)]
    pub tab_id: Option<String>,
    #[arg(long, value_parser = ["load", "domcontentloaded", "none"])]
    pub wait_until: Option<String>,
    #[arg(long)]
    pub timeout_ms: Option<u64>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserStateArgs {
    #[arg(long)]
    pub tab_id: Option<String>,
    #[arg(long)]
    pub disable_diff: bool,
    #[arg(long)]
    pub include_screenshot: bool,
    #[arg(long)]
    pub query: Option<String>,
    #[arg(long)]
    pub max_depth: Option<usize>,
    #[arg(long)]
    pub max_nodes: Option<usize>,
    /// Include structured `snapshot` element array even when `is_diff` is true
    #[arg(long)]
    pub include_snapshot: bool,
    /// Return only interactive controls while preserving original 1-based element indices
    #[arg(long)]
    pub interactive_only: bool,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserScreenshotArgs {
    #[arg(long)]
    pub tab_id: Option<String>,
    #[arg(long)]
    pub full_page: bool,
    /// Crop x,y,width,height in CSS viewport coordinates (document coordinates with --full-page)
    #[arg(long, allow_hyphen_values = true)]
    pub region: Option<String>,
    /// Limit output width in pixels after cropping (0 = native, otherwise 320..7680)
    #[arg(long)]
    pub max_width: Option<u32>,
    /// Write decoded PNG bytes to file path and omit raw data_base64 from stdout JSON
    #[arg(long)]
    pub output: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserClickArgs {
    #[arg(long)]
    pub tab_id: Option<String>,
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long)]
    pub x: Option<f64>,
    #[arg(long)]
    pub y: Option<f64>,
    #[arg(long, default_value = "left")]
    pub button: String,
    #[arg(long, default_value_t = 1)]
    pub click_count: u32,
    /// Optional snapshot_id from `browser state` to guard against stale element indices
    #[arg(long)]
    pub snapshot_id: Option<String>,
    /// Coordinate space for --x/--y: viewport (default) | document | image
    #[arg(long, value_parser = ["viewport", "document", "image"])]
    pub coordinate_space: Option<String>,
    /// Optional screenshot_id from `browser screenshot` when using --coordinate-space image
    #[arg(long)]
    pub screenshot_id: Option<String>,
    /// Bypass hit-test occlusion check before clicking
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserTypeTextArgs {
    pub text: String,
    #[arg(long)]
    pub tab_id: Option<String>,
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub selector: Option<String>,
    /// Dispatch CDP key events using US key positions for ASCII. Unicode text does not simulate IME composition
    #[arg(long)]
    pub dispatch_key_events: bool,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserSelectTextArgs {
    #[arg(
        long,
        required_unless_present = "selector",
        conflicts_with = "selector"
    )]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub text: String,
    #[arg(long, allow_hyphen_values = true)]
    pub prefix: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub suffix: Option<String>,
    #[arg(long, value_parser=["select","cursor_before","cursor_after"])]
    pub selection_type: Option<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserSetValueArgs {
    #[arg(long, required_unless_present = "selector")]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub value: String,
    #[arg(long)]
    pub tab_id: Option<String>,
    /// Bypass hit-test occlusion check before setting value
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserHoverArgs {
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long)]
    pub x: Option<f64>,
    #[arg(long)]
    pub y: Option<f64>,
    #[arg(long)]
    pub tab_id: Option<String>,
    /// Optional snapshot_id from `browser state` to guard against stale element indices
    #[arg(long)]
    pub snapshot_id: Option<String>,
    /// Coordinate space for --x/--y: viewport (default) | document | image
    #[arg(long, value_parser = ["viewport", "document", "image"])]
    pub coordinate_space: Option<String>,
    /// Optional screenshot_id from `browser screenshot` when using --coordinate-space image
    #[arg(long)]
    pub screenshot_id: Option<String>,
    /// Bypass hit-test occlusion check before hovering
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserDragArgs {
    #[arg(long)]
    pub from_element_index: Option<usize>,
    #[arg(long)]
    pub from_selector: Option<String>,
    #[arg(long)]
    pub from_x: Option<f64>,
    #[arg(long)]
    pub from_y: Option<f64>,
    #[arg(long)]
    pub to_element_index: Option<usize>,
    #[arg(long)]
    pub to_selector: Option<String>,
    #[arg(long)]
    pub to_x: Option<f64>,
    #[arg(long)]
    pub to_y: Option<f64>,
    #[arg(long)]
    pub steps: Option<u32>,
    #[arg(long)]
    pub duration_ms: Option<u64>,
    /// Optional snapshot_id from `browser state` to guard against stale element indices
    #[arg(long)]
    pub snapshot_id: Option<String>,
    /// Coordinate space for coordinates: viewport (default) | document | image
    #[arg(long, value_parser = ["viewport", "document", "image"])]
    pub coordinate_space: Option<String>,
    /// Optional screenshot_id from `browser screenshot` when using --coordinate-space image
    #[arg(long)]
    pub screenshot_id: Option<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserSelectOptionArgs {
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub value: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub label: Option<String>,
    #[arg(long)]
    pub index: Option<usize>,
    #[arg(long)]
    pub tab_id: Option<String>,
    /// Bypass hit-test occlusion check before selecting option
    #[arg(long)]
    pub force: bool,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserUploadFileArgs {
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long, required = true, num_args = 1..)]
    pub files: Vec<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserHandleDialogArgs {
    /// Accept (true, default) or dismiss (false) the dialog (positive counterpart to --dismiss)
    #[arg(long, conflicts_with = "dismiss")]
    pub accept: Option<bool>,
    /// Dismiss the dialog instead of accepting it
    #[arg(long)]
    pub dismiss: bool,
    #[arg(long, allow_hyphen_values = true)]
    pub prompt_text: Option<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserWaitForArgs {
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub text: Option<String>,
    #[arg(long)]
    pub network_idle: bool,
    #[arg(long)]
    pub timeout_ms: Option<u64>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserConsoleArgs {
    #[arg(long)]
    pub level: Option<String>,
    #[arg(long)]
    pub query: Option<String>,
    #[arg(long)]
    pub since_ms: Option<u64>,
    #[arg(long)]
    pub limit: Option<usize>,
    #[arg(long)]
    pub cursor: Option<usize>,
    #[arg(long)]
    pub clear: bool,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserNetworkArgs {
    #[arg(long)]
    pub failed_only: bool,
    #[arg(long)]
    pub status: Option<String>,
    #[arg(long)]
    pub url_pattern: Option<String>,
    #[arg(long)]
    pub resource_type: Option<String>,
    #[arg(long)]
    pub method: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    #[arg(long)]
    pub cursor: Option<usize>,
    #[arg(long)]
    pub clear: bool,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserNetworkDetailArgs {
    pub request_id: String,
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
    pub include_body: bool,
    #[arg(long)]
    pub max_bytes: Option<usize>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserInspectStyleArgs {
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long)]
    pub element_index: Option<usize>,
    #[arg(long)]
    pub snapshot_id: Option<String>,
    #[arg(long, value_delimiter = ',')]
    pub properties: Vec<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserDiagnoseArgs {
    #[arg(long)]
    pub limit: Option<usize>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserPerfArgs {
    #[arg(long)]
    pub top_n: Option<usize>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserEmulateArgs {
    /// Network preset: online, offline, slow_3g, fast_3g, 4g
    #[arg(long)]
    pub network: Option<String>,
    /// CPU throttling multiplier (1..=20)
    #[arg(long)]
    pub cpu_throttle: Option<f64>,
    #[arg(long)]
    pub user_agent: Option<String>,
    /// Emulated CSS media: screen or print
    #[arg(long)]
    pub media: Option<String>,
    /// prefers-reduced-motion: reduce or no-preference
    #[arg(long)]
    pub reduced_motion: Option<String>,
    #[arg(long)]
    pub reset: bool,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserScrollArgs {
    #[arg(long, default_value = "down")]
    pub direction: String,
    #[arg(long, default_value_t = 400.0)]
    pub amount: f64,
    #[arg(long)]
    pub tab_id: Option<String>,
    #[arg(long)]
    pub element_index: Option<usize>,
    /// Optional snapshot_id from `browser state` to guard against stale element indices
    #[arg(long)]
    pub snapshot_id: Option<String>,
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long)]
    pub x: Option<f64>,
    #[arg(long)]
    pub y: Option<f64>,
    /// Coordinate space for --x/--y: viewport (default) | document | image
    #[arg(long, value_parser = ["viewport", "document", "image"])]
    pub coordinate_space: Option<String>,
    /// Optional screenshot_id from `browser screenshot` when using --coordinate-space image
    #[arg(long)]
    pub screenshot_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserCdpArgs {
    pub method: String,
    #[arg(long, default_value = "{}")]
    pub params: String,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserHistoryArgs {
    /// History scope: tab (current tab via CDP) | browser (Chromium/Edge History DB) | all
    #[arg(long, value_parser = ["tab", "browser", "all"])]
    pub scope: Option<String>,
    /// Case-insensitive substring filter for browser-wide history URL/title
    #[arg(long)]
    pub query: Option<String>,
    #[arg(long)]
    pub limit: Option<usize>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserReloadArgs {
    #[arg(long)]
    pub ignore_cache: bool,
    #[arg(long, value_parser = ["load", "domcontentloaded", "none"])]
    pub wait_until: Option<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserExtractContentArgs {
    #[arg(long)]
    pub selector: Option<String>,
    #[arg(long)]
    pub max_chars: Option<usize>,
    /// Extract full page content instead of Readability main-content filtering
    #[arg(long)]
    pub full_page: bool,
    /// Output format: markdown (default) | text | both
    #[arg(long, value_parser = ["markdown", "text", "both"])]
    pub format: Option<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserSetViewportArgs {
    #[arg(long)]
    pub width: Option<u32>,
    #[arg(long)]
    pub height: Option<u32>,
    #[arg(long)]
    pub device_scale_factor: Option<f64>,
    #[arg(long)]
    pub mobile: bool,
    /// Emulated preferred color scheme: light | dark
    #[arg(long, value_parser = ["light", "dark"])]
    pub color_scheme: Option<String>,
    /// Reset viewport metrics and color scheme emulation to browser defaults
    #[arg(long)]
    pub reset: bool,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserPrintPdfArgs {
    #[arg(long)]
    pub landscape: bool,
    /// Disable printing CSS background colors and images
    #[arg(long)]
    pub no_background: bool,
    #[arg(long)]
    pub paper_width: Option<f64>,
    #[arg(long)]
    pub paper_height: Option<f64>,
    /// Write decoded PDF bytes to a local file path and omit raw data_base64 from stdout JSON
    #[arg(long)]
    pub output: Option<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserWaitForResponseArgs {
    /// Substring or pattern to match against response URLs
    #[arg(long)]
    pub url_pattern: String,
    /// Expected HTTP response status code (e.g. 200)
    #[arg(long)]
    pub status: Option<u16>,
    /// Include response body text in the returned JSON payload
    #[arg(long)]
    pub include_body: bool,
    #[arg(long)]
    pub timeout_ms: Option<u64>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserDownloadsArgs {
    /// Custom download directory applied via browser-level CDP `Browser.setDownloadBehavior`
    /// (persisted across CLI calls and replayed on reconnect; for multi-step download + wait
    /// workflows without CDP session resets, prefer `bifrost repl`)
    #[arg(long)]
    pub download_dir: Option<String>,
    /// Wait up to N milliseconds for in-progress downloads to complete
    #[arg(long)]
    pub wait_ms: Option<u64>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserCookiesArgs {
    #[arg(long, default_value = "get", value_parser = ["get", "set", "clear"])]
    pub action: String,
    #[arg(long, allow_hyphen_values = true)]
    pub name: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub value: Option<String>,
    #[arg(long)]
    pub url: Option<String>,
    #[arg(long)]
    pub domain: Option<String>,
    /// Required opt-in flag when clearing ALL browser cookies without --name, --url, or --domain
    #[arg(long)]
    pub all: bool,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Args, Clone, Debug)]
pub struct BrowserStorageArgs {
    #[arg(long, default_value = "local", value_parser = ["local", "session"])]
    pub kind: String,
    #[arg(long, default_value = "get", value_parser = ["get", "set", "remove", "clear"])]
    pub action: String,
    #[arg(long, allow_hyphen_values = true)]
    pub key: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub value: Option<String>,
    #[arg(long)]
    pub tab_id: Option<String>,
}

#[derive(Subcommand, Clone, Debug)]
pub enum BrowserDevtoolsAction {
    /// Read captured browser console and page error messages
    Console(Box<BrowserConsoleArgs>),
    /// List captured CDP network requests with capture_window metadata
    Network(Box<BrowserNetworkArgs>),
    /// Inspect headers and response/request body for a captured network request_id
    NetworkDetail(Box<BrowserNetworkDetailArgs>),
    /// Inspect real computed styles, box model, overflow, and center occlusion for an element
    InspectStyle(Box<BrowserInspectStyleArgs>),
    /// Capture a factual one-shot page health snapshot (errors, failed requests, nav timing)
    Diagnose(Box<BrowserDiagnoseArgs>),
    /// Read browser-native Navigation Timing, observed Web Vitals, resource sizes, and heap
    Perf(Box<BrowserPerfArgs>),
    /// Configure deterministic network, CPU, media, or UA emulation (echoes active_emulation)
    Emulate(Box<BrowserEmulateArgs>),
}

#[derive(Subcommand, Clone, Debug)]
pub enum BrowserNavigationAction {
    /// Attach to the user's already-open browser or launch using the user's default profile (pass --isolated-profile for a clean isolated profile)
    Launch {
        #[arg(long)]
        url: Option<String>,
        /// Explicitly launch a separate clean isolated profile instead of using the user's default profile
        #[arg(long, alias = "isolated")]
        isolated_profile: bool,
        /// Custom user-data-dir for an isolated browser profile (implies --isolated-profile)
        #[arg(long)]
        profile_dir: Option<String>,
        /// Named Chromium profile directory inside the default user data dir (e.g. "Default", "Profile 1")
        #[arg(long)]
        profile_directory: Option<String>,
    },
    /// Discover local Chromium browser profiles
    Profiles,
    /// Close temporary tabs and release claimed user tabs without closing them
    FinalizeTabs,
    /// Open a new browser tab
    OpenTab {
        #[arg(default_value = "about:blank")]
        url: String,
    },
    /// Bring a browser tab to the foreground by ID
    ActivateTab { tab_id: String },
    /// Navigate a tab to a URL
    Navigate(Box<BrowserNavigateArgs>),
    /// Navigate back in tab history
    Back {
        #[arg(long)]
        tab_id: Option<String>,
    },
    /// Navigate forward in tab history
    Forward {
        #[arg(long)]
        tab_id: Option<String>,
    },
    /// Inspect tab navigation history and/or Chromium/Edge browser-wide history
    History(Box<BrowserHistoryArgs>),
    /// Reload the active or specified browser tab
    Reload(Box<BrowserReloadArgs>),
    /// Configure viewport dimensions, DPR, mobile emulation, or color scheme
    SetViewport(Box<BrowserSetViewportArgs>),
}

#[derive(Subcommand, Clone, Debug)]
pub enum BrowserInteractionAction {
    /// Capture Accessibility tree (with diff) and optional screenshot for a tab
    State(Box<BrowserStateArgs>),
    /// Configure browser-level download behavior and list/wait for downloads (prefer `bifrost repl` for multi-step download + completion monitoring)
    Downloads(Box<BrowserDownloadsArgs>),
    /// Inspect, set, or clear browser cookies
    Cookies(Box<BrowserCookiesArgs>),
    /// Click an AX element index, CSS selector, or viewport coordinate
    Click(Box<BrowserClickArgs>),
    /// Insert text into focused element, element index, or CSS selector
    TypeText(Box<BrowserTypeTextArgs>),
    /// Move the pointer over an element index, CSS selector, or coordinate
    Hover(Box<BrowserHoverArgs>),
    /// Drag from a source element/selector/coordinate to a destination
    Drag(Box<BrowserDragArgs>),
    /// Attach local files to an <input type='file'> element
    UploadFile(Box<BrowserUploadFileArgs>),
    /// Accept or dismiss an active JavaScript dialog (alert/confirm/prompt)
    HandleDialog(Box<BrowserHandleDialogArgs>),
    /// Wait for a CSS selector, page text, or network idle condition
    WaitFor(Box<BrowserWaitForArgs>),
    /// Wait for a matching network HTTP response (optionally with body)
    WaitForResponse(Box<BrowserWaitForResponseArgs>),
    /// Dispatch a key chord (e.g. Return, Tab, Super+a)
    PressKey {
        key: String,
        #[arg(long)]
        tab_id: Option<String>,
        #[arg(long)]
        element_index: Option<usize>,
        #[arg(long)]
        selector: Option<String>,
    },
    /// Scroll inside a browser tab
    Scroll(Box<BrowserScrollArgs>),
    /// Evaluate JavaScript in a tab and return the value
    Eval {
        expression: String,
        #[arg(long)]
        tab_id: Option<String>,
    },
}

#[derive(Subcommand, Clone, Debug)]
pub enum RemoteBrowserAction {
    /// Check Browser Use CDP connectivity, installed browsers, and tab count
    Status {
        /// Include verbose diagnostics (installed browsers, store URLs, local agents)
        #[arg(long)]
        verbose: bool,
    },
    /// List open browser page tabs
    Tabs {
        /// Only list tabs claimed by the current automation session
        #[arg(long)]
        claimed_only: bool,
    },
    /// Claim ownership of a browser tab for the current automation session
    ClaimTab { tab_id: String },
    /// Release a previously claimed browser tab
    ReleaseTab { tab_id: String },
    /// Close a browser tab by ID
    CloseTab { tab_id: String },
    /// Print the active or specified browser tab to PDF (base64 or --output file)
    PrintPdf(Box<BrowserPrintPdfArgs>),
    /// Extract readable Markdown page content from a tab
    ExtractContent(Box<BrowserExtractContentArgs>),
    /// Inspect, set, remove, or clear localStorage/sessionStorage entries
    Storage(Box<BrowserStorageArgs>),
    /// Capture tab screenshot as base64 PNG
    Screenshot(Box<BrowserScreenshotArgs>),
    /// Replace the value of an editable element by AX index or CSS selector
    SetValue(Box<BrowserSetValueArgs>),
    /// Select an unambiguous text match or place the caret beside it in an editable field
    SelectText(Box<BrowserSelectTextArgs>),
    /// Select an option in a <select> element by value, label, or index
    SelectOption(Box<BrowserSelectOptionArgs>),
    /// Execute multiple Browser Use steps sequentially in one request
    Batch(Box<AutomationBatchArgs>),
    /// Send a raw Chrome DevTools Protocol command to a tab
    Cdp(Box<BrowserCdpArgs>),
    /// Tab launch, navigation, history, reload, and viewport subcommands
    #[command(flatten)]
    Navigation(BrowserNavigationAction),
    /// DOM state, input, wait, cookies, downloads, and eval subcommands
    #[command(flatten)]
    Interaction(BrowserInteractionAction),
    /// Web DevTools inspection, diagnostics, performance, and emulation subcommands
    #[command(flatten)]
    Devtools(BrowserDevtoolsAction),
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct BrowserHarness {
        #[command(subcommand)]
        action: RemoteBrowserAction,
    }

    #[derive(Parser)]
    struct ComputerHarness {
        #[command(subcommand)]
        action: RemoteComputerAction,
    }

    #[test]
    fn browser_select_option_and_free_value_flags_accept_hyphen_prefixed_values() {
        let sel = BrowserHarness::try_parse_from([
            "browser",
            "select-option",
            "--selector",
            "#sort",
            "--value",
            "-submitted_date",
        ])
        .expect("select-option --value -submitted_date must parse");
        match sel.action {
            RemoteBrowserAction::SelectOption(args) => {
                assert_eq!(args.selector.as_deref(), Some("#sort"));
                assert_eq!(args.value.as_deref(), Some("-submitted_date"));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let sel_label = BrowserHarness::try_parse_from([
            "browser",
            "select-option",
            "--element-index",
            "7",
            "--label",
            "-newest-first",
        ])
        .expect("select-option --label -newest-first must parse");
        match sel_label.action {
            RemoteBrowserAction::SelectOption(args) => {
                assert_eq!(args.element_index, Some(7));
                assert_eq!(args.label.as_deref(), Some("-newest-first"));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let set_val = BrowserHarness::try_parse_from([
            "browser",
            "set-value",
            "--selector",
            "#amount",
            "--value",
            "-42.5",
        ])
        .expect("browser set-value --value -42.5 must parse");
        match set_val.action {
            RemoteBrowserAction::SetValue(args) => {
                assert_eq!(args.value, "-42.5");
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let sel_text = BrowserHarness::try_parse_from([
            "browser",
            "select-text",
            "--selector",
            "#editor",
            "--text",
            "-flag",
            "--prefix",
            "-a",
            "--suffix",
            "-b",
        ])
        .expect("browser select-text hyphen values must parse");
        match sel_text.action {
            RemoteBrowserAction::SelectText(args) => {
                assert_eq!(args.text, "-flag");
                assert_eq!(args.prefix.as_deref(), Some("-a"));
                assert_eq!(args.suffix.as_deref(), Some("-b"));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let storage = BrowserHarness::try_parse_from([
            "browser",
            "storage",
            "--action",
            "set",
            "--key",
            "-pref",
            "--value",
            "-descending",
        ])
        .expect("browser storage hyphen key/value must parse");
        match storage.action {
            RemoteBrowserAction::Storage(args) => {
                assert_eq!(args.key.as_deref(), Some("-pref"));
                assert_eq!(args.value.as_deref(), Some("-descending"));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        let comp_val = ComputerHarness::try_parse_from([
            "computer",
            "set-value",
            "--element-index",
            "3",
            "--value",
            "-100",
        ])
        .expect("computer set-value --value -100 must parse");
        match comp_val.action {
            RemoteComputerAction::SetValue(args) => {
                assert_eq!(args.value, "-100");
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }
}
