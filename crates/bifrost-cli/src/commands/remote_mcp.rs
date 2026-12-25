use std::future::Future;
use std::io::{self, BufRead, Write};
use std::pin::Pin;

use bifrost_automation::policy::AutomationScope;
use bifrost_automation::AutomationManager;
use bifrost_core::{BifrostError, Result};
use clap::Args;
use serde_json::{json, Value};

use crate::commands::remote::{execute_remote_automation_json, CommandKind, RemoteOptions};

pub type McpExecFuture<'a> =
    Pin<Box<dyn Future<Output = std::result::Result<Value, String>> + Send + 'a>>;

/// Abstraction over local `AutomationManager` execution and Remote Invoke Relay execution,
/// allowing both production modes and unit tests to share the exact same MCP dispatcher.
pub trait McpExecutor: Send + Sync {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a>;
    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a>;
    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a>;
    fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a>;
}

pub struct LocalMcpExecutor(pub AutomationManager);

impl McpExecutor for LocalMcpExecutor {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        let res = self
            .0
            .execute_computer(op, args, AutomationScope::Control)
            .map_err(|e| e.to_string());
        Box::pin(async move { res })
    }

    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            self.0
                .execute_browser(op, args, AutomationScope::Control)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            self.0
                .execute_repl(args, AutomationScope::Control, AutomationScope::Control)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        let docs = self.0.repl_docs(
            args.get("topic").and_then(Value::as_str),
            AutomationScope::Control,
            AutomationScope::Control,
        );
        Box::pin(async move { Ok(docs) })
    }
}

pub struct RemoteMcpExecutor(pub RemoteOptions);

impl McpExecutor for RemoteMcpExecutor {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            execute_remote_automation_json(&self.0, CommandKind::ComputerUse, op, args)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            execute_remote_automation_json(&self.0, CommandKind::BrowserUse, op, args)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            execute_remote_automation_json(&self.0, CommandKind::BrowserUse, "repl", args)
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            execute_remote_automation_json(&self.0, CommandKind::BrowserUse, "repl_docs", args)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

#[derive(Args, Clone, Debug, Default)]
pub struct RemoteMcpArgs {
    #[arg(
        long,
        help = "Force local Bifrost automation runtime even when --client-id or BIFROST_REMOTE_CLIENT_ID is set"
    )]
    pub local: bool,
    #[arg(
        long,
        conflicts_with = "local",
        help = "Run MCP in Remote Invoke mode against the default connected remote target (or --target / --client-id)"
    )]
    pub remote: bool,
    #[arg(
        long,
        conflicts_with = "local",
        help = "Target remote client ID (or prefix / device name) to execute MCP tools over Remote Invoke"
    )]
    pub target: Option<String>,
    #[arg(
        long,
        help = "Optional explicit CDP HTTP endpoint override (e.g. http://127.0.0.1:9222)"
    )]
    pub endpoint: Option<String>,
    #[arg(
        long,
        default_value = "full",
        value_parser = ["full", "repl"],
        help = "Tool exposure mode: 'full' (all computer_* + browser_* + REPL) or 'repl' (lean 4-tool schema)"
    )]
    pub mode: String,
}

/// Resolves whether `bifrost remote mcp` should dispatch over Remote Invoke or locally.
/// Returns `Some(RemoteOptions)` for Remote Invoke mode and `None` for Local mode.
pub fn resolve_mcp_remote_options(
    args: &RemoteMcpArgs,
    remote_opts: Option<&RemoteOptions>,
) -> Option<RemoteOptions> {
    if args.local {
        return None;
    }
    let parent = remote_opts?;
    let effective_client_id = args.target.clone().or_else(|| parent.client_id.clone());
    if args.remote || effective_client_id.is_some() {
        let mut next = parent.clone();
        next.client_id = effective_client_id;
        Some(next)
    } else {
        None
    }
}

#[allow(dead_code)]
pub fn mcp_tools_schema() -> Value {
    mcp_tools_schema_for_mode("full")
}

pub fn mcp_tools_schema_for_mode(mode: &str) -> Value {
    let mut tools = repl_mcp_tools_schema();
    if mode.eq_ignore_ascii_case("repl") {
        let computer = computer_mcp_tools_schema();
        let browser = browser_mcp_tools_schema();
        if let Some(cs) = computer
            .into_iter()
            .find(|t| t["name"] == "computer_status")
        {
            tools.push(cs);
        }
        if let Some(bs) = browser.into_iter().find(|t| t["name"] == "browser_status") {
            tools.push(bs);
        }
        return Value::Array(tools);
    }
    tools.extend(computer_mcp_tools_schema());
    tools.extend(browser_mcp_tools_schema());
    Value::Array(tools)
}

fn repl_mcp_tools_schema() -> Vec<Value> {
    const DOC_TOPIC: &[&str] = &["all", "computer", "browser", "examples"];
    build_tool_schemas(&[
        (
            "automation_repl",
            "Execute JavaScript in a persistent Computer Use + Browser Use VM session (globals: computer.*, browser.*, sleep(), emitImage(), console.log).",
            &[],
            &[
                ("code", "string"),
                ("session_id", "string"),
                ("reset", "boolean"),
                ("close", "boolean"),
                ("timeout_ms", "integer"),
                ("endpoint", "string"),
            ],
            &[],
        ),
        (
            "automation_docs",
            "Return concise on-demand API docs and examples for automation_repl globals (computer.*, browser.*, emitImage).",
            &[],
            &[],
            &[("topic", DOC_TOPIC)],
        ),
    ])
}

type ToolSpec<'a> = (
    &'a str,
    &'a str,
    &'a [&'a str],
    &'a [(&'a str, &'a str)],
    &'a [(&'a str, &'a [&'a str])],
);

fn build_tool_schemas(specs: &[ToolSpec<'_>]) -> Vec<Value> {
    specs
        .iter()
        .map(|(name, desc, req, fields, enums)| {
            let mut map = serde_json::Map::new();
            for (k, ty) in *fields {
                let schema = if let Some(item_ty) = ty.strip_prefix("array:") {
                    json!({ "type": "array", "items": { "type": item_ty } })
                } else {
                    json!({ "type": ty })
                };
                map.insert((*k).to_string(), schema);
            }
            for (k, variants) in *enums {
                map.insert(
                    (*k).to_string(),
                    json!({ "type": "string", "enum": variants }),
                );
            }
            let mut input_schema = json!({ "type": "object", "properties": Value::Object(map) });
            if !req.is_empty() {
                input_schema["required"] = json!(req);
            }
            json!({ "name": name, "description": desc, "inputSchema": input_schema })
        })
        .collect()
}

fn computer_mcp_tools_schema() -> Vec<Value> {
    const COORD: &[&str] = &["logical", "image"];
    const BTN: &[&str] = &["left", "right", "middle"];
    const DIR: &[&str] = &["up", "down", "left", "right"];
    const KEY_ACT: &[&str] = &["press", "down", "up"];
    const SEL_TYPE: &[&str] = &["select", "cursor_before", "cursor_after"];
    const SCROLL_UNIT: &[&str] = &["line", "pixel", "page"];
    const APPROVE_MODE: &[&str] = &["session", "always"];
    const WIN_ACT: &[&str] = &["minimize", "fullscreen", "close"];

    build_tool_schemas(&[
        ("computer_status", "Check Computer Use OS permission readiness (Accessibility, Screen Recording), carrier app, approvals, and abort status.", &[], &[], &[]),
        ("computer_apps", "List running desktop applications, optionally including installed applications.", &[], &[("include_installed", "boolean")], &[]),
        ("computer_windows", "List visible desktop windows, optionally filtered by app name.", &[], &[("app", "string")], &[]),
        ("computer_state", "Capture structured Accessibility tree (AX Tree with diff, optional query/depth/node limits, optional document text) and optional PNG screenshot.", &[], &[("app", "string"), ("pid", "integer"), ("disable_diff", "boolean"), ("include_screenshot", "boolean"), ("include_document_text", "boolean"), ("window_id", "integer"), ("query", "string"), ("max_depth", "integer"), ("max_nodes", "integer")], &[]),
        ("computer_screenshot", "Capture a PNG screenshot of the screen, all displays, a display_index, a specific app, or a window_id (returns coordinate mapping metadata).", &[], &[("window_id", "integer"), ("app", "string"), ("display_index", "integer"), ("all_displays", "boolean")], &[]),
        ("computer_activate", "Bring a desktop application to the foreground by name or bundle ID (auto-launches if installed).", &["app"], &[("app", "string")], &[]),
        ("computer_launch_app", "Launch a desktop application by name or bundle ID.", &["app"], &[("app", "string")], &[]),
        ("computer_mouse_move", "Move the mouse cursor to an AX element_index, absolute (x, y), or relative (dx, dy) offset.", &[], &[("element_index", "integer"), ("x", "number"), ("y", "number"), ("dx", "number"), ("dy", "number"), ("relative", "boolean")], &[("coordinate_space", COORD)]),
        ("computer_window_manage", "Focus, move, resize, minimize, fullscreen, or close a desktop window by window_id or app name.", &[], &[("window_id", "integer"), ("app", "string"), ("focus", "boolean"), ("x", "number"), ("y", "number"), ("width", "number"), ("height", "number")], &[("action", WIN_ACT)]),
        ("computer_click", "Click an AX element_index or (x, y) coordinates (supports coordinate_space, prefer_ax, modifier keys, and hold duration_ms).", &[], &[("element_index", "integer"), ("x", "number"), ("y", "number"), ("click_count", "integer"), ("app", "string"), ("prefer_ax", "boolean"), ("modifiers", "array:string"), ("duration_ms", "integer")], &[("button", BTN), ("coordinate_space", COORD)]),
        ("computer_set_value", "Set the AXValue of a desktop UI element directly by element_index.", &["element_index", "value"], &[("element_index", "integer"), ("value", "string"), ("app", "string")], &[]),
        ("computer_perform_action", "Invoke a native macOS Accessibility action (e.g. AXPress, AXShowMenu, AXConfirm) on an element_index.", &["element_index", "action"], &[("element_index", "integer"), ("action", "string"), ("app", "string")], &[]),
        ("computer_perform_secondary_action", "Invoke a secondary Accessibility action (e.g. AXShowMenu) on an element_index.", &["element_index"], &[("element_index", "integer"), ("action", "string"), ("app", "string")], &[]),
        ("computer_select_text", "Select a range of text or place the caret (select, cursor_before, cursor_after) inside an AX element.", &["element_index"], &[("element_index", "integer"), ("text", "string"), ("prefix", "string"), ("suffix", "string"), ("start", "integer"), ("length", "integer"), ("app", "string")], &[("selection_type", SEL_TYPE)]),
        ("computer_type_text", "Type text into the currently focused desktop control.", &["text"], &[("text", "string"), ("app", "string")], &[]),
        ("computer_press_key", "Press, hold, or release a key chord such as Return, Tab, Escape, Super+c, Ctrl+Shift+p.", &["key"], &[("key", "string"), ("app", "string"), ("duration_ms", "integer")], &[("action", KEY_ACT)]),
        ("computer_key_down", "Press and hold a key down without releasing it.", &["key"], &[("key", "string"), ("app", "string")], &[]),
        ("computer_key_up", "Release a previously held key.", &["key"], &[("key", "string"), ("app", "string")], &[]),
        ("computer_scroll", "Scroll up/down/left/right over an element_index or coordinates using line, pixel, or page units.", &[], &[("amount", "integer"), ("element_index", "integer"), ("x", "number"), ("y", "number"), ("pages", "number")], &[("direction", DIR), ("unit", SCROLL_UNIT)]),
        ("computer_drag", "Drag the mouse from (from_x, from_y) to (to_x, to_y) with optional step interpolation and coordinate_space.", &["from_x", "from_y", "to_x", "to_y"], &[("from_x", "number"), ("from_y", "number"), ("to_x", "number"), ("to_y", "number"), ("steps", "integer"), ("duration_ms", "integer")], &[("coordinate_space", COORD)]),
        ("computer_drag_start", "Begin a staged mouse drag by pressing and holding at (x, y).", &["x", "y"], &[("x", "number"), ("y", "number"), ("modifiers", "array:string")], &[("coordinate_space", COORD)]),
        ("computer_drag_move", "Continue an active staged mouse drag toward (x, y) with optional step interpolation.", &["x", "y"], &[("x", "number"), ("y", "number"), ("steps", "integer"), ("duration_ms", "integer"), ("modifiers", "array:string")], &[("coordinate_space", COORD)]),
        ("computer_drag_end", "Finish an active staged mouse drag by releasing at (x, y).", &["x", "y"], &[("x", "number"), ("y", "number"), ("modifiers", "array:string")], &[("coordinate_space", COORD)]),
        ("computer_clipboard_get", "Read current desktop clipboard contents (plain text, HTML, Markdown, and available types).", &[], &[], &[]),
        ("computer_clipboard_set", "Write plain text (and optional HTML/Markdown) to the desktop clipboard.", &["text"], &[("text", "string"), ("html", "string"), ("markdown", "string")], &[]),
        ("computer_paste", "Paste plain text, HTML, or Markdown via clipboard while preserving previous multi-type clipboard contents.", &["text"], &[("text", "string"), ("app", "string"), ("html", "string"), ("markdown", "string")], &[]),
        ("computer_batch", "Execute multiple Computer Use operations sequentially in a single round trip.", &["steps"], &[("steps", "array:object"), ("stop_on_error", "boolean")], &[]),
        ("computer_approve_app", "Approve an application name or bundle ID for Computer Use (mode: session or always).", &["app"], &[("app", "string")], &[("mode", APPROVE_MODE)]),
        ("computer_deny_app", "Persistently deny an application name or bundle ID for Computer Use.", &["app"], &[("app", "string")], &[]),
        ("computer_clear_app_approval", "Clear any saved or session approval/denial decision for an application name or bundle ID.", &["app"], &[("app", "string")], &[]),
        ("computer_abort", "Trigger or reset the emergency automation kill-switch.", &[], &[("reset", "boolean"), ("reason", "string")], &[]),
    ])
}

fn browser_mcp_tools_schema() -> Vec<Value> {
    const WAIT_UNTIL: &[&str] = &["load", "domcontentloaded", "none"];
    const BTN: &[&str] = &["left", "right", "middle"];
    const DIR: &[&str] = &["up", "down", "left", "right"];
    const COOKIE_ACT: &[&str] = &["get", "set", "clear"];
    const STORAGE_KIND: &[&str] = &["local", "session"];
    const STORAGE_ACT: &[&str] = &["get", "set", "remove", "clear"];
    const COLOR_SCHEME: &[&str] = &["light", "dark"];
    const HISTORY_SCOPE: &[&str] = &["tab", "browser", "all"];

    build_tool_schemas(&[
        ("browser_status", "Check Browser Use CDP connectivity, installed Chromium browsers, and open tab count.", &[], &[], &[]),
        ("browser_launch", "Launch or attach to the Bifrost-managed persistent Chromium browser profile.", &[], &[("url", "string")], &[]),
        ("browser_tabs", "List open browser page tabs, optionally filtered to tabs claimed by the current session.", &[], &[("claimed_only", "boolean")], &[]),
        ("browser_profiles", "Discover local Chromium browser profiles available on the machine.", &[], &[], &[]),
        ("browser_claim_tab", "Claim ownership of a browser tab for the current automation session.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_release_tab", "Release a previously claimed browser tab.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_finalize_tabs", "Close or release all tabs claimed during the current automation session.", &[], &[], &[]),
        ("browser_open_tab", "Open a new browser tab at a URL.", &[], &[("url", "string")], &[]),
        ("browser_close_tab", "Close a browser tab by tab_id.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_activate_tab", "Bring an open browser tab to the foreground by tab_id.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_navigate", "Navigate a browser tab to a URL and optionally wait for load/domcontentloaded.", &["url"], &[("url", "string"), ("tab_id", "string"), ("timeout_ms", "integer")], &[("wait_until", WAIT_UNTIL)]),
        ("browser_back", "Navigate back one entry in the browser tab history.", &[], &[("tab_id", "string")], &[]),
        ("browser_forward", "Navigate forward one entry in the browser tab history.", &[], &[("tab_id", "string")], &[]),
        ("browser_history", "Inspect navigation history for the active/specified tab (scope='tab'), Chromium/Edge browser-wide History DB (scope='browser', no CDP needed), or both (scope='all').", &[], &[("query", "string"), ("limit", "integer"), ("tab_id", "string")], &[("scope", HISTORY_SCOPE)]),
        ("browser_reload", "Reload the active or specified browser tab with optional cache bypass and load wait.", &[], &[("ignore_cache", "boolean"), ("tab_id", "string")], &[("wait_until", WAIT_UNTIL)]),
        ("browser_set_viewport", "Configure or reset viewport width/height, DPR, mobile emulation, and light/dark color scheme.", &[], &[("width", "integer"), ("height", "integer"), ("device_scale_factor", "number"), ("mobile", "boolean"), ("reset", "boolean"), ("tab_id", "string")], &[("color_scheme", COLOR_SCHEME)]),
        ("browser_print_pdf", "Render the active or specified browser tab to a base64 PDF document.", &[], &[("landscape", "boolean"), ("print_background", "boolean"), ("paper_width", "number"), ("paper_height", "number"), ("tab_id", "string")], &[]),
        ("browser_state", "Capture structured page Accessibility tree (with element_index, bounds, iframe/OOPIF & Shadow DOM traversal, diff, query/depth/node limits) and optional PNG screenshot.", &[], &[("tab_id", "string"), ("disable_diff", "boolean"), ("include_screenshot", "boolean"), ("query", "string"), ("max_depth", "integer"), ("max_nodes", "integer")], &[]),
        ("browser_extract_content", "Extract clean readable Markdown content (with Readability main-content filtering by default, disable via full_page=true, plus Markdown tables) from the page or a matching CSS selector.", &[], &[("selector", "string"), ("max_chars", "integer"), ("full_page", "boolean"), ("tab_id", "string")], &[]),
        ("browser_downloads", "Configure download directory and list or wait for disk-verified browser downloads.", &[], &[("download_dir", "string"), ("wait_ms", "integer"), ("tab_id", "string")], &[]),
        ("browser_cookies", "Read, set, or clear browser cookies for the tab or specified domain/URL.", &[], &[("name", "string"), ("value", "string"), ("url", "string"), ("domain", "string"), ("tab_id", "string")], &[("action", COOKIE_ACT)]),
        ("browser_storage", "Inspect, set, remove, or clear localStorage or sessionStorage entries in a browser tab.", &[], &[("key", "string"), ("value", "string"), ("tab_id", "string")], &[("kind", STORAGE_KIND), ("action", STORAGE_ACT)]),
        ("browser_screenshot", "Capture a PNG screenshot of a browser tab.", &[], &[("tab_id", "string"), ("full_page", "boolean")], &[]),
        ("browser_click", "Click an AX element_index, CSS selector (with Shadow DOM/OOPIF piercing & actionability wait), or viewport (x, y) coordinate.", &[], &[("tab_id", "string"), ("element_index", "integer"), ("selector", "string"), ("x", "number"), ("y", "number"), ("click_count", "integer"), ("force", "boolean")], &[("button", BTN)]),
        ("browser_type_text", "Insert text into the focused element or target element_index/selector.", &["text"], &[("text", "string"), ("tab_id", "string"), ("element_index", "integer"), ("selector", "string")], &[]),
        ("browser_set_value", "Replace the value of an editable DOM input (including React/contenteditable) by element_index or CSS selector and dispatch input/change events.", &["value"], &[("element_index", "integer"), ("selector", "string"), ("value", "string"), ("tab_id", "string"), ("force", "boolean")], &[]),
        ("browser_hover", "Move the pointer over an element_index, CSS selector, or viewport (x, y) coordinate.", &[], &[("tab_id", "string"), ("element_index", "integer"), ("selector", "string"), ("x", "number"), ("y", "number"), ("force", "boolean")], &[]),
        ("browser_drag", "Drag from a source element/selector/coordinate to a target element/selector/coordinate.", &[], &[("tab_id", "string"), ("from_element_index", "integer"), ("from_selector", "string"), ("from_x", "number"), ("from_y", "number"), ("to_element_index", "integer"), ("to_selector", "string"), ("to_x", "number"), ("to_y", "number"), ("steps", "integer"), ("duration_ms", "integer")], &[]),
        ("browser_select_option", "Select an option in a <select> control by value, label, or option index.", &[], &[("tab_id", "string"), ("element_index", "integer"), ("selector", "string"), ("value", "string"), ("label", "string"), ("index", "integer"), ("force", "boolean")], &[]),
        ("browser_upload_file", "Attach one or more local file paths to an <input type='file'> by element_index or CSS selector.", &["files"], &[("tab_id", "string"), ("element_index", "integer"), ("selector", "string"), ("files", "array:string")], &[]),
        ("browser_handle_dialog", "Accept or dismiss an active JavaScript alert/confirm/prompt dialog.", &[], &[("tab_id", "string"), ("accept", "boolean"), ("prompt_text", "string")], &[]),
        ("browser_wait_for", "Wait for a CSS selector, text content, or network idle condition in a browser tab.", &[], &[("tab_id", "string"), ("selector", "string"), ("text", "string"), ("network_idle", "boolean"), ("timeout_ms", "integer")], &[]),
        ("browser_wait_for_response", "Wait for a matching HTTP network response in a browser tab, optionally returning the response body.", &["url_pattern"], &[("url_pattern", "string"), ("status", "integer"), ("include_body", "boolean"), ("timeout_ms", "integer"), ("tab_id", "string")], &[]),
        ("browser_console", "Read captured browser console and page error messages, optionally filtered by level or cleared.", &[], &[("tab_id", "string"), ("level", "string"), ("clear", "boolean")], &[]),
        ("browser_press_key", "Dispatch a key chord (e.g. Return, Tab, Super+a) to a tab.", &["key"], &[("key", "string"), ("tab_id", "string"), ("element_index", "integer")], &[]),
        ("browser_scroll", "Scroll a browser tab.", &[], &[("amount", "number"), ("tab_id", "string"), ("element_index", "integer"), ("x", "number"), ("y", "number")], &[("direction", DIR)]),
        ("browser_eval", "Evaluate JavaScript inside the browser tab.", &["expression"], &[("expression", "string"), ("tab_id", "string")], &[]),
        ("browser_batch", "Execute multiple Browser Use operations sequentially in a single round trip.", &["steps"], &[("steps", "array:object"), ("stop_on_error", "boolean"), ("tab_id", "string")], &[]),
        ("browser_cdp", "Send a raw Chrome DevTools Protocol command to the tab.", &["method"], &[("method", "string"), ("params", "object"), ("tab_id", "string")], &[]),
    ])
}

/// Converts a tool JSON payload into MCP `content` blocks, lifting embedded base64
/// image screenshots (top-level `data_base64`, `screenshot.data_base64`, and
/// `images[].data_base64` emitted by `emitImage()` in the JS REPL) into native MCP
/// `image` blocks so multimodal models see them directly without token bloat.
pub fn format_mcp_tool_content(mut value: Value) -> Vec<Value> {
    let mut blocks = Vec::new();
    let mut images: Vec<(String, String)> = Vec::new();

    if let Some(obj) = value.as_object_mut() {
        let top_is_image = obj
            .get("mime_type")
            .and_then(Value::as_str)
            .map(|m| m.starts_with("image/"))
            .unwrap_or(true);
        if top_is_image && obj.get("data_base64").and_then(Value::as_str).is_some() {
            if let Some(b64) = obj
                .remove("data_base64")
                .and_then(|v| v.as_str().map(str::to_string))
            {
                let mime = obj
                    .get("mime_type")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_string();
                images.push((mime, b64));
            }
        } else if let Some(shot) = obj.get_mut("screenshot").and_then(Value::as_object_mut) {
            if let Some(b64) = shot
                .remove("data_base64")
                .and_then(|v| v.as_str().map(str::to_string))
            {
                let mime = shot
                    .get("mime_type")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_string();
                images.push((mime, b64));
            }
        }
        if let Some(arr) = obj.get_mut("images").and_then(Value::as_array_mut) {
            for item in arr.iter_mut() {
                if let Some(img_obj) = item.as_object_mut() {
                    let is_img = img_obj
                        .get("mime_type")
                        .and_then(Value::as_str)
                        .map(|m| m.starts_with("image/"))
                        .unwrap_or(true);
                    if is_img && img_obj.get("data_base64").and_then(Value::as_str).is_some() {
                        if let Some(b64) = img_obj
                            .remove("data_base64")
                            .and_then(|v| v.as_str().map(str::to_string))
                        {
                            let mime = img_obj
                                .get("mime_type")
                                .and_then(Value::as_str)
                                .unwrap_or("image/png")
                                .to_string();
                            images.push((mime, b64));
                        }
                    }
                }
            }
        }
    }

    if let Some(ax_text) = value.get("ax_text").and_then(Value::as_str) {
        blocks.push(json!({ "type": "text", "text": ax_text }));
    }

    let summary = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_string());
    blocks.push(json!({ "type": "text", "text": summary }));

    for (mime, data) in images {
        blocks.push(json!({
            "type": "image",
            "data": data,
            "mimeType": mime
        }));
    }
    blocks
}

#[allow(dead_code)]
pub async fn handle_mcp_request(
    request: &Value,
    executor: &dyn McpExecutor,
    endpoint_override: Option<&str>,
) -> Option<Value> {
    handle_mcp_request_with_mode(request, executor, endpoint_override, "full").await
}

pub async fn handle_mcp_request_with_mode(
    request: &Value,
    executor: &dyn McpExecutor,
    endpoint_override: Option<&str>,
    mode: &str,
) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");

    // Notifications (no `id`) expect no JSON-RPC response.
    let id = id?;

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "bifrost-remote-automation",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": mcp_tools_schema_for_mode(mode) }
        })),
        "tools/call" => {
            let name = request
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let mut arguments = request
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                arguments = json!({});
            }
            let result = if name == "automation_repl" {
                if let Some(ep) = endpoint_override {
                    if arguments.get("endpoint").is_none() {
                        arguments["endpoint"] = json!(ep);
                    }
                }
                executor.execute_repl(&arguments).await
            } else if name == "automation_docs" {
                executor.execute_repl_docs(&arguments).await
            } else if let Some(op) = name.strip_prefix("computer_") {
                executor.execute_computer(op, &arguments).await
            } else if let Some(op) = name.strip_prefix("browser_") {
                if let Some(ep) = endpoint_override {
                    if arguments.get("endpoint").is_none() {
                        arguments["endpoint"] = json!(ep);
                    }
                }
                executor.execute_browser(op, &arguments).await
            } else {
                Err(format!("unknown MCP tool '{name}'"))
            };

            match result {
                Ok(val) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": format_mcp_tool_content(val),
                        "isError": false
                    }
                })),
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": err }],
                        "isError": true
                    }
                })),
            }
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32601,
                "message": format!("Method not found: {other}")
            }
        })),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn run_mcp_io_loop<R: BufRead, W: Write>(
    reader: R,
    writer: &mut W,
    executor: &dyn McpExecutor,
    endpoint_override: Option<&str>,
) -> Result<()> {
    run_mcp_io_loop_with_mode(reader, writer, executor, endpoint_override, "full").await
}

pub(crate) async fn run_mcp_io_loop_with_mode<R: BufRead, W: Write>(
    reader: R,
    writer: &mut W,
    executor: &dyn McpExecutor,
    endpoint_override: Option<&str>,
    mode: &str,
) -> Result<()> {
    for line in reader.lines() {
        let line = line.map_err(BifrostError::Io)?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(writer, "{err_resp}")?;
                writer.flush()?;
                continue;
            }
        };
        if let Some(resp) =
            handle_mcp_request_with_mode(&parsed, executor, endpoint_override, mode).await
        {
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

pub async fn run_mcp_stdio_server(
    args: &RemoteMcpArgs,
    remote_opts: Option<&RemoteOptions>,
) -> Result<()> {
    let executor: Box<dyn McpExecutor> =
        if let Some(remote) = resolve_mcp_remote_options(args, remote_opts) {
            Box::new(RemoteMcpExecutor(remote))
        } else {
            Box::new(LocalMcpExecutor(AutomationManager::new(
                bifrost_storage::data_dir(),
                None,
            )))
        };

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    run_mcp_io_loop_with_mode(
        stdin.lock(),
        &mut stdout,
        executor.as_ref(),
        args.endpoint.as_deref(),
        &args.mode,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::RemoteCommands;
    use parking_lot::Mutex;
    use tempfile::tempdir;

    struct MockRemoteMcpExecutor {
        calls: Mutex<Vec<(String, String, Value)>>,
        fail_next: Mutex<Option<String>>,
    }

    impl MockRemoteMcpExecutor {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail_next: Mutex::new(None),
            }
        }
    }

    impl McpExecutor for MockRemoteMcpExecutor {
        fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
            self.calls
                .lock()
                .push(("computer".to_string(), op.to_string(), args.clone()));
            let fail = self.fail_next.lock().take();
            let op_owned = op.to_string();
            Box::pin(async move {
                if let Some(msg) = fail {
                    return Err(msg);
                }
                if op_owned == "screenshot" {
                    Ok(json!({
                        "mime_type": "image/png",
                        "data_base64": "iVBORw0KGgo=",
                        "width": 1280,
                        "height": 720,
                        "scale_x": 2.0,
                        "scale_y": 2.0
                    }))
                } else {
                    Ok(json!({
                        "ax_text": "[1] button \"Save\"",
                        "screenshot": { "mime_type": "image/png", "data_base64": "AAAA" }
                    }))
                }
            })
        }

        fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
            self.calls
                .lock()
                .push(("browser".to_string(), op.to_string(), args.clone()));
            let fail = self.fail_next.lock().take();
            Box::pin(async move {
                if let Some(msg) = fail {
                    return Err(msg);
                }
                Ok(json!({
                    "tab_id": "t-remote",
                    "mime_type": "image/png",
                    "data_base64": "BBBB"
                }))
            })
        }

        fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
            self.calls
                .lock()
                .push(("repl".to_string(), "repl".to_string(), args.clone()));
            let fail = self.fail_next.lock().take();
            Box::pin(async move {
                if let Some(msg) = fail {
                    return Err(msg);
                }
                Ok(json!({
                    "ok": true,
                    "session_id": "default",
                    "value": 42,
                    "images": [
                        { "label": "before", "mime_type": "image/png", "data_base64": "IMG1==" },
                        { "label": "after", "mime_type": "image/jpeg", "data_base64": "IMG2==" }
                    ]
                }))
            })
        }

        fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
            self.calls
                .lock()
                .push(("repl".to_string(), "repl_docs".to_string(), args.clone()));
            Box::pin(
                async move { Ok(json!({ "topic": "all", "globals": ["computer", "browser"] })) },
            )
        }
    }

    #[test]
    fn resolves_local_vs_remote_mcp_mode() {
        let base_opts = RemoteOptions {
            relay_url: "https://relay.example.com".to_string(),
            client_id: None,
            allow_insecure_http: false,
            action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
                Box::default(),
            )),
        };

        assert!(resolve_mcp_remote_options(&RemoteMcpArgs::default(), Some(&base_opts)).is_none());
        assert!(resolve_mcp_remote_options(&RemoteMcpArgs::default(), None).is_none());

        let with_target = RemoteMcpArgs {
            target: Some("mac-studio".to_string()),
            ..Default::default()
        };
        let resolved = resolve_mcp_remote_options(&with_target, Some(&base_opts)).unwrap();
        assert_eq!(resolved.relay_url, "https://relay.example.com");
        assert_eq!(resolved.client_id.as_deref(), Some("mac-studio"));

        let with_remote_flag = RemoteMcpArgs {
            remote: true,
            ..Default::default()
        };
        let resolved = resolve_mcp_remote_options(&with_remote_flag, Some(&base_opts)).unwrap();
        assert!(resolved.client_id.is_none());

        let parent_with_client = RemoteOptions {
            relay_url: "https://relay.example.com".to_string(),
            client_id: Some("parent-client".to_string()),
            allow_insecure_http: false,
            action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
                Box::default(),
            )),
        };
        let resolved =
            resolve_mcp_remote_options(&RemoteMcpArgs::default(), Some(&parent_with_client))
                .unwrap();
        assert_eq!(resolved.client_id.as_deref(), Some("parent-client"));

        // Explicit --target overrides parent --client-id.
        let resolved = resolve_mcp_remote_options(&with_target, Some(&parent_with_client)).unwrap();
        assert_eq!(resolved.client_id.as_deref(), Some("mac-studio"));

        // Explicit --local forces local mode even when parent --client-id is set.
        let forced_local = RemoteMcpArgs {
            local: true,
            ..Default::default()
        };
        assert!(resolve_mcp_remote_options(&forced_local, Some(&parent_with_client)).is_none());
    }

    #[tokio::test]
    async fn mcp_remote_executor_dispatches_and_lifts_image_blocks() {
        let mock = MockRemoteMcpExecutor::new();

        // Direct screenshot payload lifts into native MCP image block.
        let shot = handle_mcp_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": "computer_screenshot", "arguments": { "app": "Notes" } }
            }),
            &mock,
            None,
        )
        .await
        .unwrap();
        assert_eq!(shot["result"]["isError"], false);
        let content = shot["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["data"], "iVBORw0KGgo=");
        assert_eq!(content[1]["mimeType"], "image/png");

        // Nested state screenshot payload lifts into text + json + image blocks.
        let state = handle_mcp_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": { "name": "computer_state", "arguments": { "query": "Save", "max_depth": 6 } }
            }),
            &mock,
            None,
        )
        .await
        .unwrap();
        assert_eq!(state["result"]["isError"], false);
        let content = state["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["text"], "[1] button \"Save\"");
        assert_eq!(content[2]["type"], "image");
        assert_eq!(content[2]["data"], "AAAA");

        // Browser call forwards endpoint_override and lifts image block.
        let browser = handle_mcp_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": { "name": "browser_screenshot", "arguments": { "full_page": true } }
            }),
            &mock,
            Some("http://127.0.0.1:9222"),
        )
        .await
        .unwrap();
        assert_eq!(browser["result"]["isError"], false);
        let bcontent = browser["result"]["content"].as_array().unwrap();
        assert_eq!(bcontent[1]["type"], "image");
        assert_eq!(bcontent[1]["data"], "BBBB");

        // Error propagation surfaces as MCP isError = true.
        *mock.fail_next.lock() = Some("remote grant denied".to_string());
        let err_resp = handle_mcp_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": { "name": "computer_click", "arguments": { "element_index": 1 } }
            }),
            &mock,
            None,
        )
        .await
        .unwrap();
        assert_eq!(err_resp["result"]["isError"], true);
        assert_eq!(
            err_resp["result"]["content"][0]["text"],
            "remote grant denied"
        );

        // Verify dispatch for newly added CUA & BUA MCP tools.
        let dispatch_cases = [
            ("computer_launch_app", r#"{"app":"com.apple.Notes"}"#),
            ("computer_mouse_move", r#"{"x":10,"y":20,"relative":false}"#),
            (
                "computer_window_manage",
                r#"{"app":"Safari","focus":true,"width":1024}"#,
            ),
            ("computer_clear_app_approval", r#"{"app":"Notes"}"#),
            ("browser_activate_tab", r#"{"tab_id":"t1"}"#),
            ("browser_back", r#"{"tab_id":"t1"}"#),
            ("browser_forward", r#"{"tab_id":"t1"}"#),
            (
                "browser_reload",
                r#"{"ignore_cache":true,"wait_until":"load"}"#,
            ),
            (
                "browser_extract_content",
                r#"{"selector":"main","max_chars":2000}"#,
            ),
            (
                "browser_downloads",
                r#"{"download_dir":"./dl","wait_ms":500}"#,
            ),
            (
                "browser_cookies",
                r#"{"action":"get","domain":"example.com"}"#,
            ),
            (
                "browser_storage",
                r#"{"kind":"local","action":"get","key":"token"}"#,
            ),
            ("computer_drag_start", r#"{"x":10,"y":20}"#),
            ("computer_drag_move", r#"{"x":30,"y":40,"steps":5}"#),
            ("computer_drag_end", r#"{"x":50,"y":60}"#),
            ("computer_clipboard_get", r#"{}"#),
            (
                "computer_clipboard_set",
                r#"{"text":"hello","html":"<b>hello</b>"}"#,
            ),
            (
                "computer_batch",
                r#"{"steps":[{"command":"status","args":{}}],"stop_on_error":true}"#,
            ),
            (
                "browser_set_viewport",
                r#"{"width":390,"height":844,"color_scheme":"dark"}"#,
            ),
            (
                "browser_print_pdf",
                r#"{"landscape":true,"print_background":false}"#,
            ),
            (
                "browser_wait_for_response",
                r#"{"url_pattern":"/api/ok","status":200,"include_body":true}"#,
            ),
            ("browser_profiles", r#"{}"#),
            ("browser_claim_tab", r#"{"tab_id":"t1"}"#),
            ("browser_release_tab", r#"{"tab_id":"t1"}"#),
            ("browser_finalize_tabs", r#"{}"#),
            (
                "browser_history",
                r#"{"scope":"browser","query":"example","limit":10,"tab_id":"t1"}"#,
            ),
            (
                "browser_batch",
                r#"{"steps":[{"command":"tabs","args":{}}],"stop_on_error":false}"#,
            ),
        ];
        for (idx, (tool_name, raw_args)) in dispatch_cases.into_iter().enumerate() {
            let (expected_kind, expected_op) = tool_name.split_once('_').unwrap();
            let args: Value = serde_json::from_str(raw_args).unwrap();
            let resp = handle_mcp_request(
                &json!({
                    "jsonrpc": "2.0",
                    "id": 14 + idx,
                    "method": "tools/call",
                    "params": { "name": tool_name, "arguments": args }
                }),
                &mock,
                None,
            )
            .await
            .unwrap();
            assert_eq!(resp["result"]["isError"], false, "failed for {tool_name}");
            let recorded = mock.calls.lock();
            let last = recorded.last().unwrap();
            assert_eq!(last.0, expected_kind);
            assert_eq!(last.1, expected_op);
        }

        let recorded = mock.calls.lock();
        assert_eq!(recorded.len(), 31);
        assert_eq!(recorded[0].0, "computer");
        assert_eq!(recorded[0].1, "screenshot");
        assert_eq!(recorded[0].2["app"], "Notes");
        assert_eq!(recorded[2].0, "browser");
        assert_eq!(recorded[2].1, "screenshot");
        assert_eq!(recorded[2].2["endpoint"], "http://127.0.0.1:9222");
    }

    #[tokio::test]
    async fn mcp_protocol_initialize_list_call_and_image_blocks() {
        let dir = tempdir().unwrap();
        let exec = LocalMcpExecutor(AutomationManager::new(dir.path().to_path_buf(), None));

        // Notification has no id -> returns None.
        assert!(handle_mcp_request(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            &exec,
            None
        )
        .await
        .is_none());

        let init = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            init["result"]["serverInfo"]["name"],
            "bifrost-remote-automation"
        );

        let list = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            &exec,
            None,
        )
        .await
        .unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        for required_tool in [
            "computer_apps",
            "computer_state",
            "computer_screenshot",
            "computer_launch_app",
            "computer_mouse_move",
            "computer_window_manage",
            "computer_click",
            "computer_set_value",
            "computer_perform_action",
            "computer_perform_secondary_action",
            "computer_select_text",
            "computer_scroll",
            "computer_drag_start",
            "computer_drag_move",
            "computer_drag_end",
            "computer_clipboard_get",
            "computer_clipboard_set",
            "computer_batch",
            "computer_key_down",
            "computer_key_up",
            "computer_approve_app",
            "computer_deny_app",
            "computer_clear_app_approval",
            "computer_abort",
            "browser_tabs",
            "browser_profiles",
            "browser_claim_tab",
            "browser_release_tab",
            "browser_finalize_tabs",
            "browser_activate_tab",
            "browser_back",
            "browser_forward",
            "browser_history",
            "browser_reload",
            "browser_set_viewport",
            "browser_print_pdf",
            "browser_state",
            "browser_extract_content",
            "browser_downloads",
            "browser_cookies",
            "browser_storage",
            "browser_hover",
            "browser_drag",
            "browser_select_option",
            "browser_upload_file",
            "browser_handle_dialog",
            "browser_wait_for",
            "browser_wait_for_response",
            "browser_console",
            "browser_batch",
        ] {
            assert!(
                tools.iter().any(|t| t["name"] == required_tool),
                "missing MCP tool schema: {required_tool}"
            );
        }
        let find_props = |tool_name: &str| {
            &tools.iter().find(|t| t["name"] == tool_name).unwrap()["inputSchema"]["properties"]
        };
        assert!(find_props("computer_apps")
            .get("include_installed")
            .is_some());
        assert!(find_props("computer_state")
            .get("include_document_text")
            .is_some());
        assert!(find_props("computer_screenshot")
            .get("all_displays")
            .is_some());
        assert!(find_props("computer_window_manage").get("action").is_some());
        assert!(find_props("computer_click").get("modifiers").is_some());
        assert!(find_props("computer_click").get("duration_ms").is_some());
        assert!(find_props("computer_scroll").get("unit").is_some());
        assert!(find_props("computer_scroll").get("pages").is_some());
        assert!(find_props("computer_screenshot")
            .get("display_index")
            .is_some());
        assert!(find_props("computer_select_text")
            .get("selection_type")
            .is_some());
        assert!(find_props("computer_approve_app").get("mode").is_some());
        assert!(find_props("browser_tabs").get("claimed_only").is_some());
        assert!(find_props("browser_extract_content")
            .get("full_page")
            .is_some());
        for force_tool in [
            "browser_click",
            "browser_hover",
            "browser_set_value",
            "browser_select_option",
        ] {
            assert!(
                find_props(force_tool).get("force").is_some(),
                "missing force property on {force_tool}"
            );
        }
        assert!(find_props("browser_set_viewport")
            .get("color_scheme")
            .is_some());
        assert!(find_props("browser_print_pdf")
            .get("print_background")
            .is_some());
        assert!(find_props("browser_wait_for_response")
            .get("url_pattern")
            .is_some());
        assert!(find_props("browser_batch").get("steps").is_some());
        assert!(find_props("browser_history").get("scope").is_some());
        assert!(find_props("browser_history").get("query").is_some());

        let call = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_status","arguments":{}}}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(call["result"]["isError"], false);

        let bcall = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"browser_status","arguments":{}}}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(bcall["result"]["isError"], false);

        let unknown = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"does_not_exist","arguments":{}}}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(unknown["result"]["isError"], true);

        let unknown_method = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":6,"method":"foo/bar"}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(unknown_method["error"]["code"], -32601);

        let blocks = format_mcp_tool_content(json!({
            "ax_text": "[1] button \"OK\"",
            "screenshot": { "mime_type": "image/png", "data_base64": "iVBORw0KGgo=" }
        }));
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[2]["type"], "image");
        assert_eq!(blocks[2]["mimeType"], "image/png");

        let direct_img = format_mcp_tool_content(json!({
            "mime_type": "image/png",
            "data_base64": "iVBORw0KGgo="
        }));
        assert_eq!(direct_img.len(), 2);
        assert_eq!(direct_img[1]["type"], "image");

        let ping = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":7,"method":"ping"}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(ping["result"], json!({}));

        let with_ep = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"browser_status","arguments":null}}),
            &exec,
            Some("http://127.0.0.1:9222"),
        )
        .await
        .unwrap();
        assert_eq!(with_ep["result"]["isError"], false);

        // Local executor error branches for unknown computer and browser sub-commands.
        let comp_err = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"computer_nonexistent","arguments":{"app":"Notes"}}}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(comp_err["result"]["isError"], true);

        let brow_err = handle_mcp_request(
            &json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"browser_nonexistent","arguments":123}}),
            &exec,
            None,
        )
        .await
        .unwrap();
        assert_eq!(brow_err["result"]["isError"], true);
    }

    #[tokio::test]
    async fn mcp_io_loop_and_content_formatting_edge_cases() {
        let mock = MockRemoteMcpExecutor::new();

        // Explicit endpoint in arguments is preserved even when endpoint_override is provided.
        let _ = handle_mcp_request(
            &json!({
                "jsonrpc": "2.0",
                "id": 20,
                "method": "tools/call",
                "params": {
                    "name": "browser_status",
                    "arguments": { "endpoint": "http://127.0.0.1:9333" }
                }
            }),
            &mock,
            Some("http://127.0.0.1:9222"),
        )
        .await
        .unwrap();
        assert_eq!(
            mock.calls.lock().last().unwrap().2["endpoint"],
            "http://127.0.0.1:9333"
        );

        // format_mcp_tool_content: ax_text + top-level data_base64 (default mime), nested without mime,
        // screenshot object without data_base64, and non-object JSON value.
        let top_default_mime = format_mcp_tool_content(json!({
            "ax_text": "[1] input",
            "data_base64": "CCCC"
        }));
        assert_eq!(top_default_mime.len(), 3);
        assert_eq!(top_default_mime[0]["text"], "[1] input");
        assert_eq!(top_default_mime[2]["type"], "image");
        assert_eq!(top_default_mime[2]["mimeType"], "image/png");
        assert_eq!(top_default_mime[2]["data"], "CCCC");

        let nested_default_mime = format_mcp_tool_content(json!({
            "ax_text": "[2] link",
            "screenshot": { "data_base64": "DDDD" }
        }));
        assert_eq!(nested_default_mime.len(), 3);
        assert_eq!(nested_default_mime[2]["mimeType"], "image/png");
        assert_eq!(nested_default_mime[2]["data"], "DDDD");

        let shot_no_b64 = format_mcp_tool_content(json!({
            "screenshot": { "width": 800 }
        }));
        assert_eq!(shot_no_b64.len(), 1);

        // Non-image binary payloads (e.g. application/pdf from browser_print_pdf) remain JSON text
        // instead of being misclassified as MCP image blocks.
        let pdf_payload = format_mcp_tool_content(json!({
            "mime_type": "application/pdf",
            "data_base64": "JVBERi0xLjQK"
        }));
        assert_eq!(pdf_payload.len(), 1);
        assert_eq!(pdf_payload[0]["type"], "text");
        assert!(pdf_payload[0]["text"]
            .as_str()
            .unwrap()
            .contains("JVBERi0xLjQK"));

        let non_obj = format_mcp_tool_content(json!(["plain", "array"]));
        assert_eq!(non_obj.len(), 1);
        assert_eq!(non_obj[0]["type"], "text");

        // End-to-end stdio JSON-RPC loop via run_mcp_io_loop:
        // blank line, malformed JSON (-32700), notification (no reply), ping, unknown method (-32601), tools/call.
        let input = [
            "",
            "   ",
            "{malformed json",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"unknown/method"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_screenshot","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"no_such_tool","arguments":{}}}"#,
        ]
        .join("\n");

        let mut out = Vec::<u8>::new();
        run_mcp_io_loop(io::Cursor::new(input.as_bytes()), &mut out, &mock, None)
            .await
            .expect("io loop succeeds");

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0]["error"]["code"], -32700);
        assert_eq!(lines[0]["id"], Value::Null);
        assert_eq!(lines[1]["id"], 1);
        assert_eq!(lines[1]["result"], json!({}));
        assert_eq!(lines[2]["id"], 2);
        assert_eq!(lines[2]["error"]["code"], -32601);
        assert_eq!(lines[3]["id"], 3);
        assert_eq!(lines[3]["result"]["isError"], false);
        assert_eq!(lines[4]["id"], 4);
        assert_eq!(lines[4]["result"]["isError"], true);

        // RemoteMcpExecutor error propagation when relay URL is unreachable/invalid.
        let remote_exec = RemoteMcpExecutor(RemoteOptions {
            relay_url: "://invalid-relay-url".to_string(),
            client_id: Some("test-client".to_string()),
            allow_insecure_http: false,
            action: RemoteCommands::Automation(crate::cli::RemoteAutomationCommands::Mcp(
                Box::default(),
            )),
        });
        assert!(remote_exec
            .execute_computer("status", &json!({}))
            .await
            .is_err());
        assert!(remote_exec
            .execute_browser("status", &json!({}))
            .await
            .is_err());
        assert!(remote_exec
            .execute_repl(&json!({ "code": "1+1" }))
            .await
            .is_err());
        assert!(remote_exec
            .execute_repl_docs(&json!({ "topic": "all" }))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn mcp_repl_mode_tools_and_multi_image_lifting() {
        let mock = MockRemoteMcpExecutor::new();

        // --mode repl exposes exactly 4 lean tools.
        let repl_list = handle_mcp_request_with_mode(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            &mock,
            None,
            "repl",
        )
        .await
        .unwrap();
        let repl_names: Vec<&str> = repl_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            repl_names,
            vec![
                "automation_repl",
                "automation_docs",
                "computer_status",
                "browser_status"
            ]
        );

        // --mode full exposes automation_repl + automation_docs + full toolset.
        let full_tools = mcp_tools_schema_for_mode("full");
        let full_arr = full_tools.as_array().unwrap();
        assert!(full_arr.len() > 60);
        assert!(full_arr.iter().any(|t| t["name"] == "automation_repl"));
        assert!(full_arr.iter().any(|t| t["name"] == "automation_docs"));

        // automation_repl forwards endpoint_override and lifts images[] into native MCP image blocks.
        let repl_resp = handle_mcp_request_with_mode(
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "automation_repl", "arguments": { "code": "emitImage('a')" } }
            }),
            &mock,
            Some("http://127.0.0.1:9222"),
            "repl",
        )
        .await
        .unwrap();
        assert_eq!(repl_resp["result"]["isError"], false);
        let content = repl_resp["result"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        let summary_text = content[0]["text"].as_str().unwrap();
        assert!(!summary_text.contains("IMG1=="));
        assert!(!summary_text.contains("IMG2=="));
        assert!(summary_text.contains("\"before\""));
        assert_eq!(
            content[1],
            json!({ "type": "image", "data": "IMG1==", "mimeType": "image/png" })
        );
        assert_eq!(
            content[2],
            json!({ "type": "image", "data": "IMG2==", "mimeType": "image/jpeg" })
        );
        assert_eq!(
            mock.calls.lock().last().unwrap().2["endpoint"],
            "http://127.0.0.1:9222"
        );

        // automation_docs dispatches to repl_docs.
        let docs_resp = handle_mcp_request_with_mode(
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "automation_docs", "arguments": { "topic": "browser" } }
            }),
            &mock,
            None,
            "repl",
        )
        .await
        .unwrap();
        assert_eq!(docs_resp["result"]["isError"], false);
        assert_eq!(mock.calls.lock().last().unwrap().1, "repl_docs");

        // Local executor exercises automation_repl & automation_docs against AutomationManager.
        let dir = tempdir().unwrap();
        let local = LocalMcpExecutor(AutomationManager::new(dir.path().to_path_buf(), None));
        let local_docs = handle_mcp_request_with_mode(
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"automation_docs","arguments":{"topic":"all"}}}),
            &local,
            None,
            "repl",
        )
        .await
        .unwrap();
        assert_eq!(local_docs["result"]["isError"], false);
        let local_repl = handle_mcp_request_with_mode(
            &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"automation_repl","arguments":{"session_id":"mcp-local","code":"21 * 2"}}}),
            &local,
            None,
            "repl",
        )
        .await
        .unwrap();
        assert_eq!(local_repl["result"]["isError"], false);
    }
}
