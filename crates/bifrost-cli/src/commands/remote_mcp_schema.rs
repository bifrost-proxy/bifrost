use serde_json::{json, Value};

#[allow(dead_code)]
pub fn mcp_tools_schema() -> Value {
    mcp_tools_schema_for_mode("full")
}

pub fn mcp_tools_schema_for_mode(mode: &str) -> Value {
    let mut tools = vec![list_devices_tool_schema()];
    if crate::commands::plugin::credential().is_some() {
        tools.push(crate::commands::plugin::schema());
    }
    tools.extend(repl_mcp_tools_schema());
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
        tools.extend(remote_device_mcp_tools_schema());
        return Value::Array(tools);
    }
    tools.extend(remote_device_mcp_tools_schema());
    tools.extend(computer_mcp_tools_schema());
    tools.extend(browser_mcp_tools_schema());
    Value::Array(tools)
}

fn list_devices_tool_schema() -> Value {
    json!({
        "name": "list_devices",
        "description": "List local machine automation readiness (Computer Use permissions, Browser Use CDP/extension status, and scopes) plus paired remote devices with their granted permission scopes (`grant_scope`, `file_access`, `computer_use`, `browser_use`). Pass any returned remote device name or id via `device` on subsequent tool calls (or `'local'` for this machine).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "probe_remote": {
                    "type": "boolean",
                    "description": "Probe the relay to verify whether paired remote devices are currently online and refresh grant scopes (default: true)."
                }
            }
        }
    })
}

fn repl_mcp_tools_schema() -> Vec<Value> {
    const DOC_TOPIC: &[&str] = &["all", "computer", "browser", "examples"];
    build_tool_schemas(&[
        (
            "automation_repl",
            "Primary Browser Use + Computer Use tool for controlling the user's running local Chrome/Edge tabs (reusing logged-in sessions; works even while the screen is locked) and paired remote devices via a persistent async QuickJS VM (globals: browser.*, browser.async.*, computer.*, computer.async.*, sleep(), asyncSleep(), parallel(), emitImage(), console.log). Key shapes: `browser.tabs()` returns `{ endpoint, tabs: [...] }` (use `.tabs`), `browser.state()` returns `{ snapshot_id, ax_text, element_count, snapshot?: { elements } }`, `browser.openTab(url)` opens a tab, and return values come from the final expression (no top-level `return`). Supports top-level await, waitForElement(), coordinate_space:'image', snapshot_id guards, and session-level device binding.",
            &[],
            &[
                ("code", "string"),
                ("session_id", "string"),
                ("reset", "boolean"),
                ("close", "boolean"),
                ("timeout_ms", "integer"),
                ("include_docs", "boolean"),
                ("endpoint", "string"),
            ],
            &[],
        ),
        (
            "automation_docs",
            "Return concise on-demand API docs and examples for automation_repl globals (computer.*, browser.*, waitForElement, emitImage).",
            &[],
            &[],
            &[("topic", DOC_TOPIC)],
        ),
    ])
}

fn remote_device_mcp_tools_schema() -> Vec<Value> {
    const FILE_ACTION: &[&str] = &[
        "read",
        "read_many",
        "scratch-dir",
        "list",
        "stat",
        "glob",
        "find",
        "hash",
        "outline",
        "write",
        "edit",
        "mkdir",
        "move",
        "delete",
        "patch",
    ];
    const JOB_ACTION: &[&str] = &["list", "status", "logs", "watch"];

    build_tool_schemas(&[
        (
            "remote_file",
            "Run policy-gated file operations on a paired remote device over Remote Invoke (requires `device` or a remote default target, plus remote `file_access` grant).",
            &["action"],
            &[
                ("path", "string"),
                ("paths", "array:string"),
                ("name", "string"),
                ("cwd", "string"),
                ("pattern", "string"),
                ("from", "string"),
                ("to", "string"),
                ("content", "string"),
                ("edits", "array:object"),
                ("patch", "string"),
                ("base_sha256", "string"),
                ("allow_overwrite", "boolean"),
                ("create_parents", "boolean"),
                ("recursive", "boolean"),
                ("max_bytes", "integer"),
                ("offset", "integer"),
                ("limit", "integer"),
            ],
            &[("action", FILE_ACTION)],
        ),
        (
            "remote_exec",
            "Execute a command on a paired remote device over Remote Invoke (requires `device` or a remote default target, plus remote `shell` grant). Prefer `program` + `args` over `shell_text`; set `detach: true` for long-running builds.",
            &[],
            &[
                ("program", "string"),
                ("args", "array:string"),
                ("shell_text", "string"),
                ("cwd", "string"),
                ("env", "object"),
                ("timeout_ms", "integer"),
                ("login", "boolean"),
                ("detach", "boolean"),
            ],
            &[],
        ),
        (
            "remote_job",
            "Inspect or rejoin locally remembered detached remote jobs (`list`, `status`, `logs`, or `watch`).",
            &[],
            &[
                ("call_id", "string"),
                ("wait_ms", "integer"),
                ("no_verify_digest", "boolean"),
            ],
            &[("action", JOB_ACTION)],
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

fn mcp_property_description(tool_name: &str, key: &str) -> Option<&'static str> {
    match (tool_name, key) {
        ("automation_repl", "code") => Some("JavaScript source to evaluate in the persistent QuickJS session (supports top-level `await`)."),
        ("automation_repl", "session_id") => Some("Persistent session identifier (default: 'default'). Remembers JS bindings and bound `device` across turns."),
        ("automation_repl", "reset") => Some("Reset the session's QuickJS VM state before evaluating `code` (default: false)."),
        ("automation_repl", "close") => Some("Close and release the session VM and clear its device binding (default: false)."),
        ("automation_repl", "timeout_ms") => Some("Execution timeout in milliseconds (default: 30000, range: 100..=120000)."),
        ("automation_repl", "include_docs") => Some("Include concise REPL API docs alongside the evaluation response (default: false)."),
        ("automation_repl", "endpoint") => Some("Optional explicit CDP HTTP endpoint override (e.g. 'http://127.0.0.1:9222')."),
        ("automation_docs", "topic") => Some("Documentation slice to return: 'all' (default), 'computer', 'browser', or 'examples'."),
        ("remote_file", "action") => Some("File operation: read, read_many, scratch-dir, list, stat, glob, find, hash, outline, write, edit, mkdir, move, delete, or patch."),
        ("remote_file", "path") => Some("Target file or directory path on the remote device (absolute or relative to `cwd`)."),
        ("remote_file", "paths") => Some("List of remote file paths (for `action: 'read_many'`)."),
        ("remote_file", "name") => Some("Scratch directory name under `cwd` (for `action: 'scratch-dir'`, default: '.bifrost-scratch')."),
        ("remote_file", "cwd") => Some("Remote working directory used to resolve relative paths."),
        ("remote_file", "pattern") => Some("Glob or regex pattern (for `glob` / `find`)."),
        ("remote_file", "from") => Some("Source path (for `action: 'move'`)."),
        ("remote_file", "to") => Some("Destination path (for `action: 'move'`)."),
        ("remote_file", "content") => Some("UTF-8 content to write (automatically base64-encoded for `action: 'write'`)."),
        ("remote_file", "edits") => Some("Array of anchored/line-range edit objects (for `action: 'edit'`)."),
        ("remote_file", "patch") => Some("Unified diff string (for `action: 'patch'`)."),
        ("remote_file", "base_sha256") => Some("Expected current SHA-256 hex digest for optimistic concurrency checks."),
        ("remote_file", "allow_overwrite") => Some("Allow overwriting an existing target file on `write` or `move` (default: false)."),
        ("remote_file", "create_parents") => Some("Create missing parent directories automatically on `write` or `mkdir` (default: false)."),
        ("remote_file", "recursive") => Some("Recursively delete a directory on `action: 'delete'` (default: false)."),
        ("remote_file", "max_bytes") => Some("Maximum byte budget to read for `read`, `read_many`, or `outline`."),
        ("remote_file", "offset") => Some("Optional 1-based starting line or byte offset for `read`."),
        ("remote_file", "limit") => Some("Optional maximum number of lines or items to return."),
        ("remote_exec", "program") => Some("Executable name or path for direct argv execution (preferred over `shell_text`)."),
        ("remote_exec", "args") => Some("Argument list passed to `program` without shell interpolation."),
        ("remote_exec", "shell_text") => Some("Raw shell command string (used when policy permits shell execution)."),
        ("remote_exec", "cwd") => Some("Working directory on the remote host."),
        ("remote_exec", "env") => Some("Optional map of environment variables (KEY -> VALUE)."),
        ("remote_exec", "timeout_ms") => Some("Remote process timeout in milliseconds."),
        ("remote_exec", "login") => Some("Run `shell_text` inside the remote user's login shell when permitted (default: false)."),
        ("remote_exec", "detach") => Some("Start as a background job and immediately return `{ call_id, status: 'running' }` (default: false)."),
        ("remote_job", "action") => Some("Job operation: 'list' (default), 'status', 'logs', or 'watch'."),
        ("remote_job", "call_id") => Some("Detached job call_id returned by `remote_exec` with `detach: true`."),
        ("remote_job", "wait_ms") => Some("Optional wait duration in milliseconds while polling terminal status (default: 0)."),
        ("remote_job", "no_verify_digest") => Some("Allow inspecting an already-finished job without an authenticated terminal digest frame (default: false)."),
        ("browser_drag", "steps") | ("computer_drag", "steps") | ("computer_drag_move", "steps") => Some("Number of intermediate interpolation steps during the drag gesture."),
        (_, "verbose") => Some("Include full diagnostic details in the status report (default: false)."),
        (_, "tab_id") => Some("Target browser tab ID from `browser_tabs` (defaults to the active tab)."),
        (_, "app") => Some("Target desktop application name or bundle ID (defaults to frontmost app)."),
        (_, "element_index") => Some("1-based AX element index returned by the latest `state` call."),
        (_, "snapshot_id") => Some("Optional snapshot_id from `state`; rejects with retryable STALE_SNAPSHOT if the AX tree has changed."),
        (_, "screenshot_id") => Some("Optional screenshot_id from a recent `screenshot` call when using `coordinate_space: 'image'`."),
        (_, "coordinate_space") => Some("Coordinate system for pointer coordinates ('logical'|'image' for desktop; 'viewport'|'document'|'image' for browser)."),
        (_, "interactive_only") => Some("Filter AX output to interactive controls only while preserving original 1-based element indices (default: false)."),
        (_, "query") => Some("Case-insensitive substring filter applied to AX element role, name, value, placeholder, or description."),
        (_, "max_depth") => Some("Maximum AX tree traversal depth."),
        (_, "max_nodes") => Some("Maximum number of AX nodes to capture."),
        (_, "disable_diff") => Some("Return the full AX tree instead of an incremental diff against the previous capture (default: false)."),
        (_, "include_screenshot") => Some("Also capture and attach a screenshot alongside the AX state (default: false)."),
        (_, "include_snapshot") => Some("Include the full structured JSON `snapshot.elements` array in addition to compact `ax_text` (default: false)."),
        (_, "include_document_text") => Some("Extract AX document text from the focused desktop document (default: false)."),
        (_, "selector") => Some("CSS selector (pierces Open/Closed Shadow DOM and same-origin iframes)."),
        (_, "force") => Some("Bypass hit-test occlusion checks before interacting (default: false)."),
        (_, "timeout_ms") => Some("Operation timeout in milliseconds."),
        (_, "max_width") => Some("Maximum output screenshot width in pixels after cropping (0 = native resolution)."),
        (_, "full_page") => Some("Capture the entire scrollable document instead of only the visible viewport (default: false)."),
        (_, "format") => Some("Output image/text format."),
        (_, "stop_on_error") => Some("Stop executing remaining batch steps when a step fails (default: true)."),
        (_, "accept") => Some("True to accept the dialog (default), false to dismiss it."),
        (_, "prefer_ax") => Some("Prefer native Accessibility AXPress before falling back to pointer click (default: true)."),
        (_, "level") => Some("Filter console messages by severity level."),
        (_, "selection_type") => Some("Selection mode: 'select', 'cursor_before', or 'cursor_after'."),
        (_, "kind") => Some("Storage area: 'local' (localStorage) or 'session' (sessionStorage)."),
        _ => None,
    }
}

fn build_tool_schemas(specs: &[ToolSpec<'_>]) -> Vec<Value> {
    specs
        .iter()
        .map(|(name, desc, req, fields, enums)| {
            let mut map = serde_json::Map::new();
            for (k, ty) in *fields {
                let mut schema = if *ty == "array:batch_step" {
                    let example = if name.starts_with("computer_") {
                        "e.g. 'activate', 'click', 'type_text', 'press_key'"
                    } else {
                        "e.g. 'navigate', 'hover', 'click', 'eval'"
                    };
                    json!({
                        "type": "array",
                        "description": format!("Ordered list of step objects, each with required 'command' (operation name without prefix, {example}) and optional 'args' object."),
                        "items": {
                            "type": "object",
                            "required": ["command"],
                            "properties": {
                                "command": {
                                    "type": "string",
                                    "description": format!("Operation name without prefix ({example}).")
                                },
                                "args": {
                                    "type": "object",
                                    "description": "Optional arguments object for the command."
                                }
                            }
                        }
                    })
                } else if *ty == "region" {
                    json!({
                        "description": "Crop region in logical/CSS coordinates: either {x, y, width, height} object or 'x,y,width,height' string.",
                        "anyOf": [
                            {
                                "type": "object",
                                "required": ["x", "y", "width", "height"],
                                "properties": {
                                    "x": { "type": "number" },
                                    "y": { "type": "number" },
                                    "width": { "type": "number" },
                                    "height": { "type": "number" }
                                }
                            },
                            { "type": "string" }
                        ]
                    })
                } else if *ty == "clip" {
                    json!({
                        "type": "object",
                        "description": "CDP clip rectangle {x, y, width, height, scale?} in CSS coordinates.",
                        "required": ["x", "y", "width", "height"],
                        "properties": {
                            "x": { "type": "number" },
                            "y": { "type": "number" },
                            "width": { "type": "number" },
                            "height": { "type": "number" },
                            "scale": { "type": "number" }
                        }
                    })
                } else if let Some(item_ty) = ty.strip_prefix("array:") {
                    json!({ "type": "array", "items": { "type": item_ty } })
                } else {
                    json!({ "type": ty })
                };
                if schema.get("description").is_none() {
                    if let Some(prop_desc) = mcp_property_description(name, k) {
                        if let Some(obj) = schema.as_object_mut() {
                            obj.insert("description".to_string(), json!(prop_desc));
                        }
                    }
                }
                map.insert((*k).to_string(), schema);
            }
            for (k, variants) in *enums {
                let mut schema = json!({ "type": "string", "enum": variants });
                if let Some(prop_desc) = mcp_property_description(name, k) {
                    if let Some(obj) = schema.as_object_mut() {
                        obj.insert("description".to_string(), json!(prop_desc));
                    }
                }
                map.insert((*k).to_string(), schema);
            }
            map.entry("device".to_string()).or_insert_with(|| {
                json!({
                    "type": "string",
                    "description": "Target device ('local' for this machine, or a paired remote device name/ID from list_devices)."
                })
            });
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
    const IMG_FMT: &[&str] = &["jpeg", "png"];

    build_tool_schemas(&[
        ("computer_status", "Check Computer Use OS permission readiness (Accessibility, Screen Recording), carrier app, approvals, and abort status.", &[], &[("verbose", "boolean")], &[]),
        ("computer_apps", "List running desktop applications, optionally including installed applications.", &[], &[("include_installed", "boolean")], &[]),
        ("computer_windows", "List visible desktop windows, optionally filtered by app name.", &[], &[("app", "string")], &[]),
        ("computer_state", "Capture structured Accessibility tree (AX Tree with diff, snapshot_id, interactive_only/query/depth/node filters, optional document text) and optional screenshot.", &[], &[("app", "string"), ("pid", "integer"), ("disable_diff", "boolean"), ("interactive_only", "boolean"), ("include_screenshot", "boolean"), ("include_document_text", "boolean"), ("include_snapshot", "boolean"), ("window_id", "integer"), ("query", "string"), ("max_depth", "integer"), ("max_nodes", "integer")], &[]),
        ("computer_screenshot", "Capture a screenshot of the screen, all displays, a display_index, a specific app, or a window_id (JPEG by default; crops region at native resolution before applying max_width; returns coordinate mapping metadata).", &[], &[("window_id", "integer"), ("app", "string"), ("display_index", "integer"), ("all_displays", "boolean"), ("max_width", "integer"), ("region", "region")], &[("format", IMG_FMT)]),
        ("computer_activate", "Bring a desktop application to the foreground by name or bundle ID (auto-launches if installed).", &["app"], &[("app", "string")], &[]),
        ("computer_launch_app", "Launch a desktop application by name or bundle ID.", &["app"], &[("app", "string")], &[]),
        ("computer_mouse_move", "Move the mouse cursor to an AX element_index, absolute (x, y), or relative (dx, dy) offset.", &[], &[("element_index", "integer"), ("snapshot_id", "string"), ("x", "number"), ("y", "number"), ("dx", "number"), ("dy", "number"), ("relative", "boolean")], &[("coordinate_space", COORD)]),
        ("computer_window_manage", "Focus, move, resize, minimize, fullscreen, or close a desktop window by window_id or app name.", &[], &[("window_id", "integer"), ("app", "string"), ("focus", "boolean"), ("x", "number"), ("y", "number"), ("width", "number"), ("height", "number")], &[("action", WIN_ACT)]),
        ("computer_click", "Click an AX element_index (with optional snapshot_id stale guard) or (x, y) coordinates (supports coordinate_space, prefer_ax, modifier keys, and hold duration_ms).", &[], &[("element_index", "integer"), ("snapshot_id", "string"), ("x", "number"), ("y", "number"), ("click_count", "integer"), ("app", "string"), ("prefer_ax", "boolean"), ("modifiers", "array:string"), ("duration_ms", "integer")], &[("button", BTN), ("coordinate_space", COORD)]),
        ("computer_set_value", "Set the AXValue of a desktop UI element directly by element_index.", &["element_index", "value"], &[("element_index", "integer"), ("snapshot_id", "string"), ("value", "string"), ("app", "string")], &[]),
        ("computer_perform_action", "Invoke a native macOS Accessibility action (e.g. AXPress, AXShowMenu, AXConfirm) on an element_index.", &["element_index", "action"], &[("element_index", "integer"), ("snapshot_id", "string"), ("action", "string"), ("app", "string")], &[]),
        ("computer_perform_secondary_action", "Invoke a secondary Accessibility action (e.g. AXShowMenu) on an element_index.", &["element_index"], &[("element_index", "integer"), ("snapshot_id", "string"), ("action", "string"), ("app", "string")], &[]),
        ("computer_select_text", "Select a range of text or place the caret (select, cursor_before, cursor_after) inside an AX element.", &["element_index"], &[("element_index", "integer"), ("snapshot_id", "string"), ("text", "string"), ("prefix", "string"), ("suffix", "string"), ("start", "integer"), ("length", "integer"), ("app", "string")], &[("selection_type", SEL_TYPE)]),
        ("computer_type_text", "Type text into the currently focused desktop control.", &["text"], &[("text", "string"), ("app", "string")], &[]),
        ("computer_press_key", "Press, hold, or release a key chord such as Return, Tab, Escape, Super+c, Ctrl+Shift+p.", &["key"], &[("key", "string"), ("app", "string"), ("duration_ms", "integer")], &[("action", KEY_ACT)]),
        ("computer_key_down", "Press and hold a key down without releasing it.", &["key"], &[("key", "string"), ("app", "string")], &[]),
        ("computer_key_up", "Release a previously held key.", &["key"], &[("key", "string"), ("app", "string")], &[]),
        ("computer_scroll", "Scroll up/down/left/right over an element_index or coordinates using line, pixel, or page units.", &[], &[("amount", "integer"), ("element_index", "integer"), ("snapshot_id", "string"), ("x", "number"), ("y", "number"), ("pages", "number"), ("app", "string")], &[("direction", DIR), ("unit", SCROLL_UNIT), ("coordinate_space", COORD)]),
        ("computer_drag", "Drag the mouse from (from_x, from_y) to (to_x, to_y) with optional step interpolation and coordinate_space.", &["from_x", "from_y", "to_x", "to_y"], &[("from_x", "number"), ("from_y", "number"), ("to_x", "number"), ("to_y", "number"), ("steps", "integer"), ("duration_ms", "integer")], &[("coordinate_space", COORD)]),
        ("computer_drag_start", "Begin a staged mouse drag by pressing and holding at (x, y).", &["x", "y"], &[("x", "number"), ("y", "number"), ("modifiers", "array:string")], &[("coordinate_space", COORD)]),
        ("computer_drag_move", "Continue an active staged mouse drag toward (x, y) with optional step interpolation.", &["x", "y"], &[("x", "number"), ("y", "number"), ("steps", "integer"), ("duration_ms", "integer"), ("modifiers", "array:string")], &[("coordinate_space", COORD)]),
        ("computer_drag_end", "Finish an active staged mouse drag by releasing at (x, y).", &["x", "y"], &[("x", "number"), ("y", "number"), ("modifiers", "array:string")], &[("coordinate_space", COORD)]),
        ("computer_clipboard_get", "Read current desktop clipboard contents (plain text + types by default; pass include_rich=true for HTML/Markdown).", &[], &[("include_rich", "boolean"), ("max_chars", "integer")], &[]),
        ("computer_clipboard_set", "Write plain text (and optional HTML/Markdown) to the desktop clipboard.", &["text"], &[("text", "string"), ("html", "string"), ("markdown", "string")], &[]),
        ("computer_paste", "Paste plain text, HTML, or Markdown via clipboard while preserving previous multi-type clipboard contents.", &["text"], &[("text", "string"), ("app", "string"), ("html", "string"), ("markdown", "string")], &[]),
        ("computer_batch", "Execute multiple Computer Use operations sequentially in a single round trip.", &["steps"], &[("steps", "array:batch_step"), ("stop_on_error", "boolean")], &[]),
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
    const BROWSER_COORD: &[&str] = &["viewport", "document", "image"];
    const COOKIE_ACT: &[&str] = &["get", "set", "clear"];
    const STORAGE_KIND: &[&str] = &["local", "session"];
    const STORAGE_ACT: &[&str] = &["get", "set", "remove", "clear"];
    const COLOR_SCHEME: &[&str] = &["light", "dark"];
    const HISTORY_SCOPE: &[&str] = &["tab", "browser", "all"];
    const EXTRACT_FMT: &[&str] = &["markdown", "text", "both"];
    const SEL_TYPE: &[&str] = &["select", "cursor_before", "cursor_after"];
    const CONSOLE_LEVEL: &[&str] = &["error", "warn", "info", "log", "debug"];

    build_tool_schemas(&[
        ("browser_status", "Check Bifrost Browser Use connectivity (extension bridge, automatic Codex compat recovery, or CDP; works even when the screen is locked), installed Chromium browsers, and open tab count. When disconnected, follow `setup_guidance`, `recommended_actions`, and `next_steps` to recover or guide the user.", &[], &[("verbose", "boolean")], &[]),
        ("browser_launch", "Attach to the user's already-open browser or launch using the user's default profile. Pass isolated_profile=true (or profile_dir) only when explicitly requesting a clean isolated profile.", &[], &[("url", "string"), ("proxy_port", "integer"), ("isolated_profile", "boolean"), ("profile_dir", "string"), ("profile_directory", "string")], &[]),
        ("browser_tabs", "List open browser page tabs, optionally filtered to tabs claimed by the current session.", &[], &[("claimed_only", "boolean")], &[]),
        ("browser_profiles", "Discover local Chromium browser profiles available on the machine.", &[], &[], &[]),
        ("browser_claim_tab", "Claim ownership of a browser tab for the current automation session.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_release_tab", "Release a previously claimed browser tab.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_finalize_tabs", "Close temporary tabs and release claimed user tabs without closing them.", &[], &[], &[]),
        ("browser_open_tab", "Open a new browser tab at a URL (background by default; pass active=true to focus it).", &[], &[("url", "string"), ("active", "boolean")], &[]),
        ("browser_close_tab", "Close a browser tab by tab_id.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_activate_tab", "Bring an open browser tab to the foreground by tab_id.", &["tab_id"], &[("tab_id", "string")], &[]),
        ("browser_navigate", "Navigate a browser tab to a URL and optionally wait for load/domcontentloaded.", &["url"], &[("url", "string"), ("tab_id", "string"), ("timeout_ms", "integer")], &[("wait_until", WAIT_UNTIL)]),
        ("browser_back", "Navigate back one entry in the browser tab history.", &[], &[("tab_id", "string")], &[]),
        ("browser_forward", "Navigate forward one entry in the browser tab history.", &[], &[("tab_id", "string")], &[]),
        ("browser_history", "Inspect navigation history for the active/specified tab (scope='tab'), Chromium/Edge browser-wide History DB (scope='browser', no CDP needed), or both (scope='all').", &[], &[("query", "string"), ("limit", "integer"), ("tab_id", "string")], &[("scope", HISTORY_SCOPE)]),
        ("browser_reload", "Reload the active or specified browser tab with optional cache bypass and load wait.", &[], &[("ignore_cache", "boolean"), ("tab_id", "string")], &[("wait_until", WAIT_UNTIL)]),
        ("browser_set_viewport", "Configure or reset viewport width/height, DPR, mobile emulation, and light/dark color scheme.", &[], &[("width", "integer"), ("height", "integer"), ("device_scale_factor", "number"), ("mobile", "boolean"), ("reset", "boolean"), ("tab_id", "string")], &[("color_scheme", COLOR_SCHEME)]),
        ("browser_print_pdf", "Render the active or specified browser tab to a PDF file (saves to disk and returns path + byte_length to avoid context bloat).", &[], &[("landscape", "boolean"), ("print_background", "boolean"), ("paper_width", "number"), ("paper_height", "number"), ("output", "string"), ("inline_base64", "boolean"), ("tab_id", "string")], &[]),
        ("browser_state", "Capture structured page Accessibility tree (with element_index, snapshot_id, interactive_only filter, bounds, iframe/OOPIF & Shadow DOM traversal, diff, query/depth/node limits) and optional PNG screenshot.", &[], &[("tab_id", "string"), ("disable_diff", "boolean"), ("interactive_only", "boolean"), ("include_screenshot", "boolean"), ("include_snapshot", "boolean"), ("query", "string"), ("max_depth", "integer"), ("max_nodes", "integer")], &[]),
        ("browser_extract_content", "Extract clean readable Markdown content (Readability main-content by default; full_page=true for whole doc; format=markdown|text|both).", &[], &[("selector", "string"), ("max_chars", "integer"), ("full_page", "boolean"), ("tab_id", "string")], &[("format", EXTRACT_FMT)]),
        ("browser_downloads", "Configure download directory and list or wait for disk-verified browser downloads.", &[], &[("download_dir", "string"), ("wait_ms", "integer"), ("tab_id", "string")], &[]),
        ("browser_cookies", "Read, set, or clear browser cookies (clear scopes by name/url/domain, or requires explicit all=true to clear all browser cookies).", &[], &[("name", "string"), ("value", "string"), ("url", "string"), ("domain", "string"), ("all", "boolean"), ("tab_id", "string")], &[("action", COOKIE_ACT)]),
        ("browser_storage", "Inspect, set, remove, or clear localStorage or sessionStorage entries in a browser tab.", &[], &[("key", "string"), ("value", "string"), ("tab_id", "string")], &[("kind", STORAGE_KIND), ("action", STORAGE_ACT)]),
        ("browser_screenshot", "Capture a PNG screenshot of a browser tab (returns screenshot_id + coordinate mapping metadata; pass coordinate_space='image' on click/hover/drag/scroll to let Bifrost map screenshot pixels automatically).", &[], &[("tab_id", "string"), ("full_page", "boolean"), ("max_width", "integer"), ("region", "region"), ("clip", "clip")], &[]),
        ("browser_click", "Click an AX element_index (with optional snapshot_id guard), CSS selector (with Shadow DOM/OOPIF piercing & actionability wait), or (x, y) coordinate (supports coordinate_space: viewport|document|image).", &[], &[("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("x", "number"), ("y", "number"), ("screenshot_id", "string"), ("click_count", "integer"), ("force", "boolean")], &[("button", BTN), ("coordinate_space", BROWSER_COORD)]),
        ("browser_type_text", "Insert text into the focused element or target element_index/selector (pass dispatch_key_events=true to dispatch per-character keyDown/keyUp events using US ASCII key positions, without IME composition. Check status and pending_dialog for interruption).", &["text"], &[("text", "string"), ("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("dispatch_key_events", "boolean")], &[]),
        ("browser_select_text", "Select unique text in an editable field. Use prefix and suffix to disambiguate, selection_type select, cursor_before or cursor_after.", &["text"], &[("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("text", "string"), ("prefix", "string"), ("suffix", "string")], &[("selection_type", SEL_TYPE)]),
        ("browser_set_value", "Replace the value of an editable DOM input (including React/contenteditable) by element_index or CSS selector and dispatch input/change events.", &["value"], &[("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("value", "string"), ("tab_id", "string"), ("force", "boolean")], &[]),
        ("browser_hover", "Move the pointer over an element_index, CSS selector, or (x, y) coordinate (supports coordinate_space: viewport|document|image).", &[], &[("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("x", "number"), ("y", "number"), ("screenshot_id", "string"), ("force", "boolean")], &[("coordinate_space", BROWSER_COORD)]),
        ("browser_drag", "Drag from a source element/selector/coordinate to a target element/selector/coordinate (supports coordinate_space: viewport|document|image and structured from/to objects).", &[], &[("tab_id", "string"), ("snapshot_id", "string"), ("screenshot_id", "string"), ("from_element_index", "integer"), ("from_selector", "string"), ("from_x", "number"), ("from_y", "number"), ("to_element_index", "integer"), ("to_selector", "string"), ("to_x", "number"), ("to_y", "number"), ("steps", "integer"), ("duration_ms", "integer")], &[("coordinate_space", BROWSER_COORD)]),
        ("browser_select_option", "Select one or more options in a <select> (including <select multiple>) by value/label/index or values/labels/indices.", &[], &[("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("value", "string"), ("label", "string"), ("index", "integer"), ("values", "array:string"), ("labels", "array:string"), ("indices", "array:integer"), ("additive", "boolean"), ("force", "boolean")], &[]),
        ("browser_upload_file", "Attach one or more local file paths to an <input type='file'> by element_index or CSS selector.", &["files"], &[("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("files", "array:string")], &[]),
        ("browser_handle_dialog", "Accept or dismiss an active JavaScript alert/confirm/prompt dialog.", &[], &[("tab_id", "string"), ("accept", "boolean"), ("prompt_text", "string")], &[]),
        ("browser_wait_for", "Wait for a CSS selector, text content, or network idle condition in a browser tab.", &[], &[("tab_id", "string"), ("selector", "string"), ("text", "string"), ("network_idle", "boolean"), ("timeout_ms", "integer")], &[]),
        ("browser_wait_for_response", "Wait for a matching HTTP network response in a browser tab, optionally returning the response body.", &["url_pattern"], &[("url_pattern", "string"), ("status", "integer"), ("include_body", "boolean"), ("timeout_ms", "integer"), ("tab_id", "string")], &[]),
        ("browser_console", "Read captured browser console and page error messages with stack frames and capture_window provenance.", &[], &[("tab_id", "string"), ("query", "string"), ("since_ms", "integer"), ("limit", "integer"), ("cursor", "integer"), ("clear", "boolean")], &[("level", CONSOLE_LEVEL)]),
        ("browser_network", "List captured CDP network requests/failures for the tab with capture_window metadata and pagination.", &[], &[("tab_id", "string"), ("failed_only", "boolean"), ("status", "string"), ("url_pattern", "string"), ("resource_type", "string"), ("method", "string"), ("limit", "integer"), ("cursor", "integer"), ("clear", "boolean")], &[]),
        ("browser_network_detail", "Inspect headers and response/request body for a captured request_id with explicit body_available semantics.", &["request_id"], &[("request_id", "string"), ("include_body", "boolean"), ("max_bytes", "integer"), ("tab_id", "string")], &[]),
        ("browser_inspect_style", "Inspect real computed styles, box model, scroll overflow, and center-point occlusion for a selector or element_index.", &[], &[("selector", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("properties", "array:string"), ("tab_id", "string")], &[]),
        ("browser_diagnose", "Capture a factual one-shot page health snapshot (URL, console errors with stacks, failed requests, nav timing, capture_window).", &[], &[("limit", "integer"), ("tab_id", "string")], &[]),
        ("browser_perf", "Read browser-native Navigation Timing, observed Web Vitals (null when unobserved), slowest/largest resources, and heap usage.", &[], &[("top_n", "integer"), ("tab_id", "string")], &[]),
        ("browser_emulate", "Apply or reset deterministic network preset, CPU throttle, UA, extra headers, media, or reduced-motion overrides (echoes active_emulation).", &[], &[("network", "string"), ("cpu_throttle", "number"), ("user_agent", "string"), ("media", "string"), ("reduced_motion", "string"), ("reset", "boolean"), ("tab_id", "string")], &[]),
        ("browser_press_key", "Dispatch a key chord (e.g. Return, Tab, Super+a) to a tab.", &["key"], &[("key", "string"), ("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string")], &[]),
        ("browser_scroll", "Scroll a browser tab (supports coordinate_space: viewport|document|image).", &[], &[("amount", "number"), ("tab_id", "string"), ("element_index", "integer"), ("snapshot_id", "string"), ("selector", "string"), ("x", "number"), ("y", "number"), ("screenshot_id", "string")], &[("direction", DIR), ("coordinate_space", BROWSER_COORD)]),
        ("browser_eval", "Evaluate JavaScript inside the browser tab.", &["expression"], &[("expression", "string"), ("tab_id", "string")], &[]),
        ("browser_batch", "Execute multiple Browser Use operations sequentially in a single round trip.", &["steps"], &[("steps", "array:batch_step"), ("stop_on_error", "boolean"), ("tab_id", "string")], &[]),
        ("browser_cdp", "Send a raw Chrome DevTools Protocol command to the tab.", &["method"], &[("method", "string"), ("params", "object"), ("tab_id", "string")], &[]),
    ])
}
