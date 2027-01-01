use std::collections::HashMap;
use std::future::Future;
use std::io::{BufRead, Write};
use std::pin::Pin;

use bifrost_automation::policy::AutomationScope;
use bifrost_automation::AutomationManager;
use bifrost_core::{BifrostError, Result};
use clap::Args;
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;

#[path = "remote_mcp_payload.rs"]
mod payload;

#[cfg(test)]
pub(crate) use payload::{enforce_mcp_image_budget_with_cap, MAX_MCP_INLINE_IMAGE_BYTES};
pub use payload::{enrich_mcp_error_guidance, MAX_MCP_TEXT_BYTES};
pub(crate) use payload::{format_mcp_tool_content_with_pdf, truncate_mcp_text_block};

use crate::commands::remote::{
    execute_remote_automation_json, execute_remote_exec_json, execute_remote_file_json,
    execute_remote_job_json, list_paired_remote_devices, lookup_saved_connection_relay_url,
    CommandKind, RemoteOptions,
};

pub type McpExecFuture<'a> =
    Pin<Box<dyn Future<Output = std::result::Result<Value, String>> + Send + 'a>>;

/// Abstraction over local `AutomationManager` execution, Remote Invoke Relay execution,
/// and cross-device routing, allowing production modes and unit tests to share the exact
/// same MCP dispatcher.
pub trait McpExecutor: Send + Sync {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a>;
    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a>;
    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a>;
    fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a>;

    fn list_devices<'a>(&'a self, _args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            Ok(json!({
                "default_target": "local",
                "local": { "id": "local" },
                "remote_devices": []
            }))
        })
    }

    fn execute_computer_on<'a>(
        &'a self,
        _device: Option<&'a str>,
        op: &'a str,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.execute_computer(op, args)
    }

    fn execute_browser_on<'a>(
        &'a self,
        _device: Option<&'a str>,
        op: &'a str,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.execute_browser(op, args)
    }

    fn execute_repl_on<'a>(
        &'a self,
        _device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.execute_repl(args)
    }

    fn execute_repl_docs_on<'a>(
        &'a self,
        _device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        self.execute_repl_docs(args)
    }

    fn execute_remote_file_on<'a>(
        &'a self,
        _device: Option<&'a str>,
        _args: &'a Value,
    ) -> McpExecFuture<'a> {
        Box::pin(async {
            Err(
                "remote_file requires a paired remote device target (pass `device: '<name-or-id>'`)"
                    .to_string(),
            )
        })
    }

    fn execute_remote_exec_on<'a>(
        &'a self,
        _device: Option<&'a str>,
        _args: &'a Value,
    ) -> McpExecFuture<'a> {
        Box::pin(async {
            Err(
                "remote_exec requires a paired remote device target (pass `device: '<name-or-id>'`)"
                    .to_string(),
            )
        })
    }

    fn execute_remote_job_on<'a>(
        &'a self,
        _device: Option<&'a str>,
        _args: &'a Value,
    ) -> McpExecFuture<'a> {
        Box::pin(async { Err("remote_job is unavailable on this executor".to_string()) })
    }
}

pub struct LocalMcpExecutor(pub AutomationManager);

impl LocalMcpExecutor {
    async fn local_device_summary(&self) -> Value {
        let report = self.0.status_report().await;
        let mut summary = json!({
            "id": "local",
            "platform": report.permissions.platform,
            "carrier": report.permissions.carrier.display_name,
            "computer_use_supported": report.permissions.computer_use_supported,
            "computer_use_ready": report.permissions.computer_use_ready,
            "browser_connected": report.browser.connected,
            "browser_connection_mode": report.browser.connection_mode,
            "browser_open_tabs": report.browser.open_tabs,
            "scopes": {
                "computer_use": if report.permissions.computer_use_ready { "control" } else { "unavailable" },
                "browser_use": if report.browser.connected { "control" } else { "disconnected" },
            },
            "setup_guidance": report.browser.setup_guidance,
        });
        if let Some(obj) = summary.as_object_mut() {
            if let Some(ref ar) = report.browser.auto_recovery {
                obj.insert("auto_recovery".to_string(), json!(ar));
            }
            if !report.browser.connected && !report.browser.recommended_actions.is_empty() {
                obj.insert(
                    "recommended_actions".to_string(),
                    json!(report.browser.recommended_actions),
                );
                obj.insert("next_steps".to_string(), json!(report.browser.next_steps));
            }
        }
        summary
    }
}

fn map_remote_mcp_err(err: BifrostError) -> String {
    if let BifrostError::Config(ref raw) = err {
        if bifrost_automation::error::StructuredAutomationError::from_json_str(raw).is_some() {
            return raw.clone();
        }
    }
    err.to_string()
}

pub(crate) fn select_preferred_remote_repl_kind(op: &str, args: &Value) -> CommandKind {
    if op == "repl" {
        if let Some(code) = args.get("code").and_then(Value::as_str) {
            let uses_computer = code.contains("computer.") || code.contains("computer[");
            let uses_browser = code.contains("browser.") || code.contains("browser[");
            if uses_computer && !uses_browser {
                return CommandKind::ComputerUse;
            }
        }
    }
    CommandKind::BrowserUse
}

pub(crate) fn is_remote_repl_kind_scope_denied(err_msg: &str) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    lower.contains("grant_scope_mismatch")
        || lower.contains("does not allow command kind")
        || lower.contains("browser use is disabled")
        || lower.contains("computer use is disabled")
        || (lower.contains("policy_denied")
            && (lower.contains("browser_use")
                || lower.contains("browser use")
                || lower.contains("computer_use")
                || lower.contains("computer use")))
}

pub(crate) async fn execute_with_repl_kind_fallback<F, Fut>(
    preferred: CommandKind,
    mut run: F,
) -> std::result::Result<Value, String>
where
    F: FnMut(CommandKind) -> Fut,
    Fut: Future<Output = std::result::Result<Value, BifrostError>>,
{
    match run(preferred).await {
        Ok(val) => Ok(val),
        Err(first_err) => {
            let first_msg = map_remote_mcp_err(first_err);
            if is_remote_repl_kind_scope_denied(&first_msg) {
                let fallback = match preferred {
                    CommandKind::BrowserUse => CommandKind::ComputerUse,
                    _ => CommandKind::BrowserUse,
                };
                match run(fallback).await {
                    Ok(val) => Ok(val),
                    Err(second_err) => Err(map_remote_mcp_err(second_err)),
                }
            } else {
                Err(first_msg)
            }
        }
    }
}

pub(crate) fn prepare_remote_browser_args(op: &str, args: &Value) -> Value {
    if op == "print_pdf" && args.get("output").is_some() {
        let mut cloned = args.clone();
        if let Some(obj) = cloned.as_object_mut() {
            obj.remove("output");
        }
        cloned
    } else {
        args.clone()
    }
}

async fn execute_remote_repl_routed(
    opts: &RemoteOptions,
    op: &str,
    args: &Value,
) -> std::result::Result<Value, String> {
    let preferred = select_preferred_remote_repl_kind(op, args);
    execute_with_repl_kind_fallback(preferred, |kind| {
        execute_remote_automation_json(opts, kind, op, args)
    })
    .await
}

impl McpExecutor for LocalMcpExecutor {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        let res = self
            .0
            .execute_computer(op, args, AutomationScope::Control)
            .map_err(|e| e.to_structured().to_compact_json());
        Box::pin(async move { res })
    }

    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            self.0
                .execute_browser(op, args, AutomationScope::Control)
                .await
                .map_err(|e| e.to_structured().to_compact_json())
        })
    }

    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            self.0
                .execute_repl(args, AutomationScope::Control, AutomationScope::Control)
                .await
                .map_err(|e| e.to_structured().to_compact_json())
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

    fn list_devices<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        let probe_remote = args
            .get("probe_remote")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        Box::pin(async move {
            let local = self.local_device_summary().await;
            let remote_devices = list_paired_remote_devices(probe_remote).await;
            Ok(json!({
                "default_target": "local",
                "local": local,
                "remote_devices": remote_devices,
            }))
        })
    }
}

#[allow(dead_code)]
pub struct RemoteMcpExecutor(pub RemoteOptions);

impl McpExecutor for RemoteMcpExecutor {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            execute_remote_automation_json(&self.0, CommandKind::ComputerUse, op, args)
                .await
                .map_err(map_remote_mcp_err)
        })
    }

    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move {
            let forwarded = prepare_remote_browser_args(op, args);
            execute_remote_automation_json(&self.0, CommandKind::BrowserUse, op, &forwarded)
                .await
                .map_err(map_remote_mcp_err)
        })
    }

    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move { execute_remote_repl_routed(&self.0, "repl", args).await })
    }

    fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        Box::pin(async move { execute_remote_repl_routed(&self.0, "repl_docs", args).await })
    }
}

/// Cross-device MCP executor that serves both local automation and paired remote machines
/// from a single registered MCP stdio server using the optional `device` / `target` tool argument.
pub struct UnifiedMcpExecutor {
    local: LocalMcpExecutor,
    default_remote: Option<RemoteOptions>,
    default_relay_url: String,
    repl_session_devices: parking_lot::RwLock<HashMap<String, String>>,
}

impl UnifiedMcpExecutor {
    pub fn new(
        manager: AutomationManager,
        default_remote: Option<RemoteOptions>,
        default_relay_url: String,
    ) -> Self {
        Self {
            local: LocalMcpExecutor(manager),
            default_remote,
            default_relay_url,
            repl_session_devices: parking_lot::RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn resolve_repl_device_selector(
        &self,
        explicit_device: Option<&str>,
        args: &Value,
    ) -> Option<String> {
        let session_id = args
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string();
        let closing = args.get("close").and_then(Value::as_bool).unwrap_or(false);
        let cleaned = explicit_device
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut bindings = self.repl_session_devices.write();
        if let Some(dev) = cleaned {
            if closing {
                bindings.remove(&session_id);
            } else {
                bindings.insert(session_id, dev.clone());
            }
            return Some(dev);
        }
        let existing = bindings.get(&session_id).cloned();
        if closing {
            bindings.remove(&session_id);
        }
        existing
    }

    pub(crate) fn resolve_remote_for_device(&self, device: Option<&str>) -> Option<RemoteOptions> {
        match device.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sel)
                if sel.eq_ignore_ascii_case("local")
                    || sel.eq_ignore_ascii_case("self")
                    || sel.eq_ignore_ascii_case("localhost") =>
            {
                None
            }
            Some(sel) => {
                let relay_url = lookup_saved_connection_relay_url(Some(sel))
                    .unwrap_or_else(|| self.default_relay_url.clone());
                Some(RemoteOptions {
                    relay_url,
                    client_id: Some(sel.to_string()),
                    allow_insecure_http: self
                        .default_remote
                        .as_ref()
                        .is_some_and(|r| r.allow_insecure_http),
                    action: crate::cli::RemoteCommands::Automation(
                        crate::cli::RemoteAutomationCommands::Mcp(Box::default()),
                    ),
                })
            }
            None => self.default_remote.clone(),
        }
    }
}

impl McpExecutor for UnifiedMcpExecutor {
    fn execute_computer<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_computer_on(None, op, args)
    }

    fn execute_browser<'a>(&'a self, op: &'a str, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_browser_on(None, op, args)
    }

    fn execute_repl<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_repl_on(None, args)
    }

    fn execute_repl_docs<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        self.execute_repl_docs_on(None, args)
    }

    fn list_devices<'a>(&'a self, args: &'a Value) -> McpExecFuture<'a> {
        let probe_remote = args
            .get("probe_remote")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let default_target = self
            .default_remote
            .as_ref()
            .map(|r| {
                r.client_id
                    .clone()
                    .unwrap_or_else(|| "remote:default".to_string())
            })
            .unwrap_or_else(|| "local".to_string());
        Box::pin(async move {
            let local = self.local.local_device_summary().await;
            let remote_devices = list_paired_remote_devices(probe_remote).await;
            Ok(json!({
                "default_target": default_target,
                "local": local,
                "remote_devices": remote_devices,
            }))
        })
    }

    fn execute_computer_on<'a>(
        &'a self,
        device: Option<&'a str>,
        op: &'a str,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        if let Some(remote) = self.resolve_remote_for_device(device) {
            Box::pin(async move {
                execute_remote_automation_json(&remote, CommandKind::ComputerUse, op, args)
                    .await
                    .map_err(map_remote_mcp_err)
            })
        } else {
            self.local.execute_computer(op, args)
        }
    }

    fn execute_browser_on<'a>(
        &'a self,
        device: Option<&'a str>,
        op: &'a str,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        if let Some(remote) = self.resolve_remote_for_device(device) {
            Box::pin(async move {
                let forwarded = prepare_remote_browser_args(op, args);
                execute_remote_automation_json(&remote, CommandKind::BrowserUse, op, &forwarded)
                    .await
                    .map_err(map_remote_mcp_err)
            })
        } else {
            self.local.execute_browser(op, args)
        }
    }

    fn execute_repl_on<'a>(
        &'a self,
        device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        let effective = self.resolve_repl_device_selector(device, args);
        if let Some(remote) = self.resolve_remote_for_device(effective.as_deref()) {
            Box::pin(async move { execute_remote_repl_routed(&remote, "repl", args).await })
        } else {
            self.local.execute_repl(args)
        }
    }

    fn execute_repl_docs_on<'a>(
        &'a self,
        device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        if let Some(remote) = self.resolve_remote_for_device(device) {
            Box::pin(async move { execute_remote_repl_routed(&remote, "repl_docs", args).await })
        } else {
            self.local.execute_repl_docs(args)
        }
    }

    fn execute_remote_file_on<'a>(
        &'a self,
        device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        let Some(remote) = self.resolve_remote_for_device(device) else {
            return Box::pin(async {
                Err(
                    "remote_file requires a paired remote device target (received local target).\nNext step: Call `list_devices` to find paired remote device names/IDs and pass `device: '<name-or-id>'`."
                        .to_string(),
                )
            });
        };
        Box::pin(async move {
            execute_remote_file_json(&remote, args)
                .await
                .map_err(map_remote_mcp_err)
        })
    }

    fn execute_remote_exec_on<'a>(
        &'a self,
        device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        let Some(remote) = self.resolve_remote_for_device(device) else {
            return Box::pin(async {
                Err(
                    "remote_exec requires a paired remote device target (received local target).\nNext step: Call `list_devices` to find paired remote device names/IDs and pass `device: '<name-or-id>'`."
                        .to_string(),
                )
            });
        };
        Box::pin(async move {
            execute_remote_exec_json(&remote, args)
                .await
                .map_err(map_remote_mcp_err)
        })
    }

    fn execute_remote_job_on<'a>(
        &'a self,
        device: Option<&'a str>,
        args: &'a Value,
    ) -> McpExecFuture<'a> {
        let remote = self
            .resolve_remote_for_device(device)
            .unwrap_or_else(|| RemoteOptions {
                relay_url: self.default_relay_url.clone(),
                client_id: None,
                allow_insecure_http: self
                    .default_remote
                    .as_ref()
                    .is_some_and(|r| r.allow_insecure_http),
                action: crate::cli::RemoteCommands::Automation(
                    crate::cli::RemoteAutomationCommands::Mcp(Box::default()),
                ),
            });
        Box::pin(async move {
            execute_remote_job_json(&remote, args)
                .await
                .map_err(map_remote_mcp_err)
        })
    }
}

#[derive(Args, Clone, Debug)]
pub struct RemoteMcpArgs {
    #[arg(
        long,
        help = "Force local Bifrost automation runtime even when --client-id or BIFROST_REMOTE_CLIENT_ID is set"
    )]
    pub local: bool,
    #[arg(
        long,
        conflicts_with = "local",
        help = "Run MCP in Remote Invoke mode against the default connected remote target (or --target / --device / --client-id)"
    )]
    pub remote: bool,
    #[arg(skip)]
    pub target: Option<String>,
    #[arg(
        long,
        help = "Optional explicit CDP HTTP endpoint override (e.g. http://127.0.0.1:9222)"
    )]
    pub endpoint: Option<String>,
    #[arg(
        long,
        default_value = "repl",
        value_parser = ["full", "repl"],
        help = "Tool exposure mode: 'repl' (default lean 8-tool schema: list_devices + REPL + status + remote_file/exec/job) or 'full' (all atomic computer_* + browser_* + remote_* + REPL)"
    )]
    pub mode: String,
}

impl Default for RemoteMcpArgs {
    fn default() -> Self {
        Self {
            local: false,
            remote: false,
            target: None,
            endpoint: None,
            mode: "repl".to_string(),
        }
    }
}

/// Top-level `bifrost mcp` arguments (adds `--device` alias without colliding with
/// `bifrost remote`'s global `--client-id` / `--device` flag).
#[derive(Args, Clone, Debug)]
pub struct LocalMcpArgs {
    #[arg(
        long,
        help = "Force local Bifrost automation runtime even when --client-id or BIFROST_REMOTE_CLIENT_ID is set"
    )]
    pub local: bool,
    #[arg(
        long,
        conflicts_with = "local",
        help = "Run MCP in Remote Invoke mode against the default connected remote target (or --device / --target)"
    )]
    pub remote: bool,
    #[arg(
        long = "device",
        alias = "target",
        alias = "client-id",
        value_name = "DEVICE",
        conflicts_with = "local",
        help = "Target remote device name or client ID prefix for Remote Invoke (aliases: --target, --client-id)"
    )]
    pub target: Option<String>,
    #[arg(
        long,
        help = "Optional explicit CDP HTTP endpoint override (e.g. http://127.0.0.1:9222)"
    )]
    pub endpoint: Option<String>,
    #[arg(
        long,
        default_value = "repl",
        value_parser = ["full", "repl"],
        help = "Tool exposure mode: 'repl' (default lean 8-tool schema: list_devices + REPL + status + remote_file/exec/job) or 'full' (all atomic computer_* + browser_* + remote_* + REPL)"
    )]
    pub mode: String,
}

impl From<LocalMcpArgs> for RemoteMcpArgs {
    fn from(args: LocalMcpArgs) -> Self {
        Self {
            local: args.local,
            remote: args.remote,
            target: args.target,
            endpoint: args.endpoint,
            mode: args.mode,
        }
    }
}

/// Resolves whether `bifrost mcp` / `bifrost remote mcp` should default to Remote Invoke or Local mode.
/// Returns `Some(RemoteOptions)` for Remote Invoke default and `None` for Local default.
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

#[path = "remote_mcp_schema.rs"]
mod schema;
#[allow(unused_imports)]
pub use schema::{mcp_tools_schema, mcp_tools_schema_for_mode};

/// Converts a tool JSON payload into MCP `content` blocks, lifting embedded base64
/// image screenshots into native MCP `image` blocks (capped at 2 MiB total), offloading
/// PDF base64 payloads (top-level and nested REPL `value`) to disk, and enforcing compact
/// valid-JSON truncation at 32 KiB so multimodal models stay within token budgets.
#[cfg_attr(not(test), allow(dead_code))]
pub fn format_mcp_tool_content(value: Value) -> Vec<Value> {
    format_mcp_tool_content_with_pdf(value, false, None, false)
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn format_mcp_tool_content_with_options(value: Value, keep_snapshot: bool) -> Vec<Value> {
    format_mcp_tool_content_with_pdf(value, keep_snapshot, None, false)
}

pub(crate) fn extract_device_override(arguments: &mut Value) -> Option<String> {
    let obj = arguments.as_object_mut()?;
    let device = obj
        .remove("device")
        .and_then(|v| v.as_str().map(str::to_string));
    let target = obj
        .remove("target")
        .and_then(|v| v.as_str().map(str::to_string));
    device
        .or(target)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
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
            let device = extract_device_override(&mut arguments);
            let result = if name == "plugin" && device.is_none() {
                super::plugin::mcp(arguments.clone()).await
            } else if name == "list_devices" {
                executor.list_devices(&arguments).await
            } else if name == "automation_repl" {
                if let Some(ep) = endpoint_override {
                    if arguments.get("endpoint").is_none() {
                        arguments["endpoint"] = json!(ep);
                    }
                }
                executor
                    .execute_repl_on(device.as_deref(), &arguments)
                    .await
            } else if name == "automation_docs" {
                executor
                    .execute_repl_docs_on(device.as_deref(), &arguments)
                    .await
            } else if name == "remote_file" {
                executor
                    .execute_remote_file_on(device.as_deref(), &arguments)
                    .await
            } else if name == "remote_exec" {
                executor
                    .execute_remote_exec_on(device.as_deref(), &arguments)
                    .await
            } else if name == "remote_job" {
                executor
                    .execute_remote_job_on(device.as_deref(), &arguments)
                    .await
            } else if let Some(op) = name.strip_prefix("computer_") {
                executor
                    .execute_computer_on(device.as_deref(), op, &arguments)
                    .await
            } else if let Some(op) = name.strip_prefix("browser_") {
                if let Some(ep) = endpoint_override {
                    if arguments.get("endpoint").is_none() {
                        arguments["endpoint"] = json!(ep);
                    }
                }
                executor
                    .execute_browser_on(device.as_deref(), op, &arguments)
                    .await
            } else {
                Err(format!("unknown MCP tool '{name}'"))
            };

            let keep_snapshot = arguments
                .get("include_snapshot")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let pdf_output = arguments
                .get("output")
                .and_then(Value::as_str)
                .map(str::to_string);
            let pdf_inline = arguments
                .get("inline_base64")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match result {
                Ok(val) => {
                    let is_batch_failure = matches!(name, "computer_batch" | "browser_batch")
                        && val.get("ok").and_then(Value::as_bool) == Some(false);
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": format_mcp_tool_content_with_pdf(
                                val,
                                keep_snapshot,
                                pdf_output.as_deref(),
                                pdf_inline,
                            ),
                            "isError": is_batch_failure
                        }
                    }))
                }
                Err(err) => {
                    let enriched = enrich_mcp_error_guidance(name, err);
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": truncate_mcp_text_block(enriched) }],
                            "isError": true
                        }
                    }))
                }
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

pub(crate) fn mcp_request_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("s:{s}"),
        other => format!("v:{other}"),
    }
}

pub(crate) fn extract_cancelled_request_id(request: &Value) -> Option<String> {
    let method = request.get("method").and_then(Value::as_str)?;
    if !matches!(method, "notifications/cancelled" | "$/cancelRequest") {
        return None;
    }
    let req_id = request
        .pointer("/params/requestId")
        .or_else(|| request.pointer("/params/request_id"))
        .or_else(|| request.pointer("/params/id"))
        .filter(|v| !v.is_null())?;
    Some(mcp_request_id_key(req_id))
}

async fn write_mcp_json_line<W: AsyncWrite + Unpin>(writer: &mut W, value: &Value) -> Result<()> {
    let mut line = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(BifrostError::Io)?;
    writer.flush().await.map_err(BifrostError::Io)?;
    Ok(())
}

/// Async JSON-RPC stdio loop that executes `tools/call` concurrently while continuing to read
/// stdin so MCP `notifications/cancelled` promptly aborts and cleans up slow in-flight calls.
pub(crate) async fn run_mcp_async_io_loop<R, W>(
    mut reader: R,
    writer: &mut W,
    executor: &dyn McpExecutor,
    endpoint_override: Option<&str>,
    mode: &str,
) -> Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut in_flight: HashMap<String, (u64, oneshot::Sender<()>)> = HashMap::new();
    let mut next_seq: u64 = 0;
    type PendingMcpTask<'a> =
        Pin<Box<dyn Future<Output = (String, u64, Option<Option<Value>>)> + 'a>>;
    let mut pending_tasks: FuturesUnordered<PendingMcpTask<'_>> = FuturesUnordered::new();
    let mut line = String::new();
    let mut eof = false;

    loop {
        if eof && pending_tasks.is_empty() {
            break;
        }

        tokio::select! {
            biased;
            completed = pending_tasks.next(), if !pending_tasks.is_empty() => {
                if let Some((id_key, seq, outcome)) = completed {
                    if in_flight.get(&id_key).is_some_and(|(s, _)| *s == seq) {
                        in_flight.remove(&id_key);
                    }
                    if let Some(Some(resp)) = outcome {
                        write_mcp_json_line(writer, &resp).await?;
                    }
                }
            }
            read_res = reader.read_line(&mut line), if !eof => {
                let n = read_res.map_err(BifrostError::Io)?;
                if n == 0 {
                    eof = true;
                    continue;
                }
                let trimmed = line.trim().to_string();
                line.clear();
                if trimmed.is_empty() {
                    continue;
                }
                let parsed: Value = match serde_json::from_str(&trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        let err_resp = json!({
                            "jsonrpc": "2.0",
                            "id": Value::Null,
                            "error": { "code": -32700, "message": format!("Parse error: {e}") }
                        });
                        write_mcp_json_line(writer, &err_resp).await?;
                        continue;
                    }
                };
                if let Some(cancel_key) = extract_cancelled_request_id(&parsed) {
                    if let Some((_, cancel_tx)) = in_flight.remove(&cancel_key) {
                        let _ = cancel_tx.send(());
                    }
                    continue;
                }
                let Some(id) = parsed.get("id") else {
                    continue;
                };
                let method = parsed.get("method").and_then(Value::as_str).unwrap_or("");
                if method != "tools/call" {
                    if let Some(resp) =
                        handle_mcp_request_with_mode(&parsed, executor, endpoint_override, mode).await
                    {
                        write_mcp_json_line(writer, &resp).await?;
                    }
                    continue;
                }
                let id_key = mcp_request_id_key(id);
                next_seq = next_seq.wrapping_add(1);
                let seq = next_seq;
                let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
                if let Some((_, prev_tx)) = in_flight.insert(id_key.clone(), (seq, cancel_tx)) {
                    let _ = prev_tx.send(());
                }
                pending_tasks.push(Box::pin(async move {
                    let outcome = tokio::select! {
                        biased;
                        _ = cancel_rx => None,
                        resp = handle_mcp_request_with_mode(&parsed, executor, endpoint_override, mode) => Some(resp),
                    };
                    (id_key, seq, outcome)
                }));
            }
        }
    }

    in_flight.clear();
    Ok(())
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
    mut reader: R,
    writer: &mut W,
    executor: &dyn McpExecutor,
    endpoint_override: Option<&str>,
    mode: &str,
) -> Result<()> {
    let mut input_bytes = Vec::new();
    reader
        .read_to_end(&mut input_bytes)
        .map_err(BifrostError::Io)?;
    let mut out_bytes = Vec::new();
    run_mcp_async_io_loop(
        tokio::io::BufReader::new(input_bytes.as_slice()),
        &mut out_bytes,
        executor,
        endpoint_override,
        mode,
    )
    .await?;
    writer.write_all(&out_bytes).map_err(BifrostError::Io)?;
    writer.flush().map_err(BifrostError::Io)?;
    Ok(())
}

pub async fn run_mcp_stdio_server(
    args: &RemoteMcpArgs,
    remote_opts: Option<&RemoteOptions>,
) -> Result<()> {
    crate::process::owner::stdio("Bifrost MCP");
    let default_remote = resolve_mcp_remote_options(args, remote_opts);
    let default_relay_url = remote_opts
        .map(|o| o.relay_url.clone())
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| bifrost_storage::DEFAULT_REMOTE_BASE_URL.to_string());
    let executor = UnifiedMcpExecutor::new(
        AutomationManager::new(bifrost_storage::data_dir(), None),
        default_remote,
        default_relay_url,
    );

    let stdin = tokio::io::BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    run_mcp_async_io_loop(
        stdin,
        &mut stdout,
        &executor,
        args.endpoint.as_deref(),
        &args.mode,
    )
    .await
}

#[cfg(test)]
#[path = "remote_mcp_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "remote_mcp_extra_tests.rs"]
mod extra_tests;
