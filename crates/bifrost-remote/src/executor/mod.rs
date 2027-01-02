use std::collections::BTreeMap;
use std::future::Future;
use std::io::{Read as _, Write as _};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_command::{
    CanonicalQueryCommand, SearchArgs, TrafficGetArgs, TrafficListArgs, TrafficListDirection,
};
use bifrost_core::{BifrostError, Result};
use bifrost_storage::{RemoteShellSet, RemoteShellStore};
use futures_util::StreamExt;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use regex::Regex;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command as TokioCommand;
use tracing::{debug, info, warn};

use crate::audit_log::{log_executor, ExecutorEvent};
use crate::host::{RemoteHostContext, RemoteQueryBackend, RemoteSearchEvent};
use crate::types::{is_allowed_command, RemoteCommand, RemoteInvokeResponse, ShellExecMode};

mod file_dispatch;
mod query;
mod shell_exec;
mod shell_policy;

use query::path_is_within;
pub(crate) use query::sha1_hex;
use shell_policy::{
    effective_timeouts, timeout_policy_note, EffectiveTimeouts, ResolvedShellPolicy,
    ShellProcessGroupGuard,
};
const MAX_ID_LEN: usize = 20;
const MAX_QUERY_LEN: usize = 500;
const MAX_HOST_LEN: usize = 200;
const MAX_URL_LEN: usize = 500;
const MAX_PATH_LEN: usize = 500;
const MAX_CONTENT_TYPE_LEN: usize = 100;
const MAX_CLIENT_IP_LEN: usize = 45;
const MAX_CLIENT_APP_LEN: usize = 200;
const MAX_TRAFFIC_LIST_LIMIT: usize = 100;
const REQUEST_TIMEOUT_SECS: u64 = 30;
const SEARCH_STREAM_TIMEOUT_SECS: u64 = 600;
const DEFAULT_SHELL_OUTPUT_MAX_BYTES: usize = 4 * 1024 * 1024; // PR#2: bumped 64 KiB -> 4 MiB; binary-safe stream path lands in PR#3
#[allow(dead_code)]
// Retained for backward-compat reference; PR#3a switched to idle-timeout primary liveness.
const DEFAULT_SHELL_TIMEOUT_MS: u64 = 30_000;
/// PR#3a: default idle timeout for shell.exec.
const DEFAULT_IDLE_TIMEOUT_MS: u64 = 300_000;
/// PR#3a: heartbeat tick interval (floor of idle-timeout granularity).
const HEARTBEAT_INTERVAL_MS: u64 = 10_000;
const PTY_POST_EXIT_DRAIN_MS: u64 = 500;
/// PR#3b: elapsed wall-clock after which the executor emits a single
/// StreamFrame::Reconnect advisory so receivers can swap relay
/// connections BEFORE the relay's 30-minute hard limit hits. 27 min
/// gives receivers ~3 min to tear down + re-establish.
const RELAY_RECONNECT_HINT_MS: u64 = 27 * 60 * 1000;

const ALLOWED_METHODS: &[&str] = &[
    "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "CONNECT", "TRACE",
];
const ALLOWED_PROTOCOLS: &[&str] = &["http", "https", "ws", "wss", "h3"];
const ALLOWED_DIRECTIONS: &[&str] = &["backward", "forward"];

pub struct RemoteInvokeExecutor {
    pub(super) admin_host: String,
    pub(super) admin_port: u16,
    pub(super) http: reqwest::Client,
    pub(super) query_backend: Option<Arc<dyn RemoteQueryBackend>>,
    pub(super) keepawake_manager: Option<bifrost_power::SharedKeepAwakeManager>,
}
#[derive(Debug, serde::Deserialize, Default)]
struct CommandArgs {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    request_body: Option<bool>,
    #[serde(default)]
    response_body: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    cursor: Option<u64>,
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    status_min: Option<u16>,
    #[serde(default)]
    status_max: Option<u16>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    content_type: Option<String>,
    #[serde(default)]
    client_ip: Option<String>,
    #[serde(default)]
    client_app: Option<String>,
    #[serde(default)]
    has_rule_hit: Option<bool>,
    #[serde(default)]
    is_websocket: Option<bool>,
    #[serde(default)]
    is_sse: Option<bool>,
    #[serde(default)]
    is_tunnel: Option<bool>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct TrafficQueryResult {
    records: Vec<TrafficSummaryRow>,
    server_sequence: u64,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct TrafficSummaryRow {
    id: String,
    seq: u64,
    m: String,
    h: String,
    p: String,
    s: u16,
    res_sz: usize,
    dur: u64,
    proto: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
struct SearchResultRow {
    record: TrafficSummaryRow,
    matches: Vec<SearchMatchRow>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
struct SearchMatchRow {
    field: String,
    preview: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
struct SearchProgressPayload {
    total_searched: usize,
    total_matched: usize,
}

#[allow(dead_code)]
#[derive(Debug, Clone, serde::Deserialize)]
struct SearchDonePayload {
    total_searched: usize,
    total_matched: usize,
    has_more: bool,
}

#[inline(never)]
fn box_async<F, Fut>(build: F) -> std::pin::Pin<Box<Fut>>
where
    F: FnOnce() -> Fut,
{
    Box::pin(build())
}

impl RemoteInvokeExecutor {
    pub fn new(admin_host: &str, admin_port: u16) -> Self {
        // This executor only constructs plain HTTP Admin URLs.
        let http = bifrost_core::http_client::webpki_client_builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()
            .expect("failed to build reqwest client for RemoteInvokeExecutor");
        Self {
            admin_host: admin_host.to_string(),
            admin_port,
            http,
            query_backend: None,
            keepawake_manager: None,
        }
    }

    pub fn new_with_host(admin_host: &str, admin_port: u16, host: RemoteHostContext) -> Self {
        let mut executor = Self::new(admin_host, admin_port);
        executor.query_backend = host.query_backend;
        executor.keepawake_manager = host.keepawake_manager;
        executor
    }

    pub(super) fn private_shell_env(&self) -> impl Iterator<Item = &'static str> {
        crate::runtime::remote_execution::private_shell_env()
    }

    pub async fn execute(&self, command: &RemoteCommand) -> Result<RemoteInvokeResponse> {
        self.execute_with_stdout_sink(command, None, |_| async { Ok(()) })
            .await
    }

    pub async fn execute_with_stdout_sink<F, Fut>(
        &self,
        command: &RemoteCommand,
        stdin_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
        mut on_stdout: F,
    ) -> Result<RemoteInvokeResponse>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        if crate::runtime::remote_broker::broker_client_configured() {
            return crate::runtime::remote_broker::execute_via_main_broker(
                command,
                stdin_rx,
                &mut on_stdout,
            )
            .await
            .map_err(BifrostError::Config);
        }
        if crate::runtime::remote_execution::should_isolate_remote_execution() {
            return Err(BifrostError::Config(
                "Remote Invoke worker execution broker is not configured".to_string(),
            ));
        }
        // Auto-trigger keep-awake on every remote call (all kinds, including
        // read-only). Manager internally decides whether to acquire based
        // on mode; on non-macOS this is a cheap no-op.
        if let Some(mgr) = &self.keepawake_manager {
            mgr.on_remote_call();
        } else if let Err(error) = self.notify_remote_call_via_admin().await {
            debug!(error = %error, "remote invoke keep-awake notification failed");
        }
        let start = Instant::now();
        let transport_validation = match command.query.as_ref() {
            Some(query) => self.validate_query_transport_kind(command.kind, query),
            None => Ok(()),
        };
        let query_result = match transport_validation {
            Err(error) => Err(error),
            Ok(()) => match command.kind {
                crate::types::CommandKind::QueryReadonly => {
                    let command_label = command.summary_label().to_string();
                    if !is_allowed_command(&command_label) {
                        let stderr = format!("command '{}' is not allowed", command_label);
                        log_executor(command.kind, ExecutorEvent::NotAllowlisted);
                        Err(BifrostError::Config(stderr))
                    } else if let Some(query) = &command.query {
                        self.validate_query(query)?;
                        box_async(|| self.dispatch_query_with_stdout_sink(query, &mut on_stdout))
                            .await
                    } else if command.command == "status" || command.command == "admin.http" {
                        box_async(|| self.dispatch_with_stdout_sink(command, &mut on_stdout)).await
                    } else {
                        Err(BifrostError::Config(
                            "legacy remote query commands are not supported".to_string(),
                        ))
                    }
                }
                crate::types::CommandKind::ShellExec => {
                    return box_async(|| {
                        self.execute_shell_exec(command, stdin_rx, &mut on_stdout)
                    })
                    .await;
                }
                crate::types::CommandKind::File => {
                    let body = box_async(|| self.execute_file_op(command)).await?;
                    self.emit_stdout(&mut on_stdout, body).await
                }
                crate::types::CommandKind::PowerMgmt => {
                    let body = box_async(|| self.execute_power_op(command)).await?;
                    self.emit_stdout(&mut on_stdout, body).await
                }
                crate::types::CommandKind::ImGateway => {
                    return box_async(|| self.execute_im_gateway_op(command)).await;
                }
                crate::types::CommandKind::ComputerUse => {
                    match box_async(|| self.execute_computer_op(command)).await {
                        Ok(body) => self.emit_stdout(&mut on_stdout, body).await,
                        Err(e) => Err(e),
                    }
                }
                crate::types::CommandKind::BrowserUse => {
                    match box_async(|| self.execute_browser_op(command)).await {
                        Ok(body) => self.emit_stdout(&mut on_stdout, body).await,
                        Err(e) => Err(e),
                    }
                }
            },
        };
        let duration_ms = start.elapsed().as_millis() as u64;

        match query_result {
            Ok(body) => {
                let stdout_digest = (!body.is_empty()).then(|| sha1_hex(&body));
                log_executor(
                    command.kind,
                    ExecutorEvent::Completed {
                        duration_ms,
                        body_len: body.len(),
                    },
                );
                Ok(RemoteInvokeResponse {
                    exit_code: 0,
                    stdout: (!body.is_empty()).then_some(body),
                    stderr: None,
                    stdout_digest,
                    stderr_digest: None,
                    duration_ms,
                    ..Default::default()
                })
            }
            Err(e) => {
                let (exit_code, stderr) = match &e {
                    BifrostError::Config(raw) => {
                        if let Some(structured) =
                            bifrost_automation::error::StructuredAutomationError::from_json_str(raw)
                        {
                            (structured.exit_code(), raw.clone())
                        } else {
                            (-1, e.to_string())
                        }
                    }
                    _ => (-1, e.to_string()),
                };
                log_executor(
                    command.kind,
                    ExecutorEvent::Failed {
                        duration_ms,
                        error_bytes: stderr.len(),
                    },
                );
                Ok(RemoteInvokeResponse {
                    exit_code,
                    stdout: None,
                    stderr: Some(stderr.clone()),
                    stdout_digest: None,
                    stderr_digest: Some(sha1_hex(&stderr)),
                    duration_ms,
                    ..Default::default()
                })
            }
        }
    }

    /// Dispatch a remote `power.mgmt` command against this executor's
    /// keep-awake manager. Returns a JSON string for the response body.
    ///
    /// Supported commands:
    /// - `status`                    — return full Status
    /// - `on`                        — activate assertion (one-shot)
    /// - `off`                       — release assertion (one-shot)
    /// - `set_mode` (args: {"mode":".."}) — change mode
    async fn execute_power_op(&self, command: &RemoteCommand) -> Result<String> {
        let Some(mgr) = self.keepawake_manager.clone() else {
            return self.execute_power_op_via_admin(command).await;
        };
        let cmd = command.command.as_str();
        match cmd {
            "status" => {
                let st = mgr.status();
                serde_json::to_string(&st)
                    .map_err(|e| BifrostError::Config(format!("serialize status: {e}")))
            }
            "on" => {
                mgr.activate_once()
                    .map_err(|e| BifrostError::Config(format!("activate: {e}")))?;
                let st = mgr.status();
                serde_json::to_string(&st)
                    .map_err(|e| BifrostError::Config(format!("serialize status: {e}")))
            }
            "off" => {
                mgr.release_once()
                    .map_err(|e| BifrostError::Config(format!("release: {e}")))?;
                let st = mgr.status();
                serde_json::to_string(&st)
                    .map_err(|e| BifrostError::Config(format!("serialize status: {e}")))
            }
            "set_mode" => {
                #[derive(serde::Deserialize)]
                struct Args {
                    mode: String,
                }
                let args: Args = command
                    .args_json
                    .as_deref()
                    .ok_or_else(|| BifrostError::Config("missing args".to_string()))
                    .and_then(|s| {
                        serde_json::from_str(s).map_err(|e| BifrostError::Config(e.to_string()))
                    })?;
                let mode: bifrost_power::Mode =
                    args.mode
                        .parse()
                        .map_err(|e: bifrost_power::ParseModeError| {
                            BifrostError::Config(e.to_string())
                        })?;
                mgr.set_mode(mode)
                    .map_err(|e| BifrostError::Config(format!("set_mode: {e}")))?;
                let st = mgr.status();
                serde_json::to_string(&st)
                    .map_err(|e| BifrostError::Config(format!("serialize status: {e}")))
            }
            other => Err(BifrostError::Config(format!(
                "unknown power command: {other}"
            ))),
        }
    }

    async fn notify_remote_call_via_admin(&self) -> Result<()> {
        self.admin_power_request(reqwest::Method::POST, "remote-call", None)
            .await
            .map(|_| ())
    }

    async fn execute_power_op_via_admin(&self, command: &RemoteCommand) -> Result<String> {
        match command.command.as_str() {
            "status" => {
                self.admin_power_request(reqwest::Method::GET, "status", None)
                    .await
            }
            "on" => {
                self.admin_power_request(reqwest::Method::POST, "on", None)
                    .await
            }
            "off" => {
                self.admin_power_request(reqwest::Method::POST, "off", None)
                    .await
            }
            "set_mode" => {
                let body = command.args_json.clone().ok_or_else(|| {
                    BifrostError::Config("missing args for power set_mode".to_string())
                })?;
                self.admin_power_request(reqwest::Method::POST, "mode", Some(body))
                    .await
            }
            other => Err(BifrostError::Config(format!(
                "unknown power command: {other}"
            ))),
        }
    }

    async fn admin_power_request(
        &self,
        method: reqwest::Method,
        operation: &str,
        body: Option<String>,
    ) -> Result<String> {
        let url = format!(
            "http://{}:{}/_bifrost/api/power/{operation}",
            self.admin_host, self.admin_port
        );
        let mut request = self.http.request(method, &url);
        if let Some(body) = body {
            request = request
                .header("content-type", "application/json")
                .body(body);
        }
        let response = request.send().await.map_err(|error| {
            BifrostError::Network(format!("power.{operation} request failed: {error}"))
        })?;
        let status = response.status();
        let body = response.text().await.map_err(|error| {
            BifrostError::Network(format!("read power.{operation} response failed: {error}"))
        })?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(BifrostError::Network(format!(
                "power.{operation} returned HTTP {status}: {body}"
            )))
        }
    }

    async fn execute_computer_op(&self, command: &RemoteCommand) -> Result<String> {
        let args: serde_json::Value = match command.args_json.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => serde_json::from_str(raw).map_err(|e| {
                BifrostError::Config(format!("invalid computer_use args_json: {e}"))
            })?,
            _ => serde_json::json!({}),
        };
        let manager = crate::shared_automation_manager(Some(self.admin_port));
        let value = match command.command.as_str() {
            "repl" => manager
                .execute_repl(&args, command.computer_use, command.browser_use)
                .await
                .map_err(|e| BifrostError::Config(e.to_structured().to_compact_json()))?,
            "repl_docs" => manager.repl_docs(
                args.get("topic").and_then(serde_json::Value::as_str),
                command.computer_use,
                command.browser_use,
            ),
            _ => {
                let op = command.command.clone();
                let scope = command.computer_use;
                tokio::task::spawn_blocking(move || manager.execute_computer(&op, &args, scope))
                    .await
                    .map_err(|e| {
                        BifrostError::Config(format!("computer_use task join error: {e}"))
                    })?
                    .map_err(|e| BifrostError::Config(e.to_structured().to_compact_json()))?
            }
        };
        serde_json::to_string(&value)
            .map_err(|e| BifrostError::Config(format!("serialize computer_use response: {e}")))
    }

    fn resolve_browser_op_timeout(command: &RemoteCommand, args: &serde_json::Value) -> Duration {
        if let Some(ms) = command.timeout_ms.filter(|ms| *ms > 0) {
            return Duration::from_millis(ms.clamp(500, 600_000));
        }
        if command.command == "repl" {
            let ms = args
                .get("timeout_ms")
                .or_else(|| args.get("timeoutMs"))
                .and_then(serde_json::Value::as_u64)
                .filter(|ms| *ms > 0)
                .unwrap_or(120_000);
            return Duration::from_millis(ms.clamp(1_000, 600_000));
        }
        let arg_ms = args
            .get("timeout_ms")
            .or_else(|| args.get("timeoutMs"))
            .or_else(|| {
                (command.command == "downloads")
                    .then(|| args.get("wait_ms"))
                    .flatten()
            })
            .and_then(serde_json::Value::as_u64)
            .filter(|ms| *ms > 0);
        match arg_ms {
            Some(ms) => Duration::from_millis(ms.saturating_add(15_000).clamp(5_000, 120_000)),
            None => Duration::from_secs(45),
        }
    }

    fn browser_op_timeout_error(command_name: &str, timeout: Duration) -> BifrostError {
        BifrostError::Config(
            bifrost_automation::config::AutomationError::BrowserCdp(format!(
                "browser '{command_name}' timed out after {}ms",
                timeout.as_millis()
            ))
            .to_structured()
            .to_compact_json(),
        )
    }

    async fn execute_browser_op(&self, command: &RemoteCommand) -> Result<String> {
        let args: serde_json::Value = match command.args_json.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => serde_json::from_str(raw)
                .map_err(|e| BifrostError::Config(format!("invalid browser_use args_json: {e}")))?,
            _ => serde_json::json!({}),
        };
        let manager = crate::shared_automation_manager(Some(self.admin_port));
        let op_timeout = Self::resolve_browser_op_timeout(command, &args);
        let value = match command.command.as_str() {
            "repl_docs" => manager.repl_docs(
                args.get("topic").and_then(serde_json::Value::as_str),
                command.computer_use,
                command.browser_use,
            ),
            "repl" => tokio::time::timeout(
                op_timeout,
                manager.execute_repl(&args, command.computer_use, command.browser_use),
            )
            .await
            .map_err(|_| Self::browser_op_timeout_error("repl", op_timeout))?
            .map_err(|e| BifrostError::Config(e.to_structured().to_compact_json()))?,
            _ => tokio::time::timeout(
                op_timeout,
                manager.execute_browser(&command.command, &args, command.browser_use),
            )
            .await
            .map_err(|_| Self::browser_op_timeout_error(&command.command, op_timeout))?
            .map_err(|e| BifrostError::Config(e.to_structured().to_compact_json()))?,
        };
        serde_json::to_string(&value)
            .map_err(|e| BifrostError::Config(format!("serialize browser_use response: {e}")))
    }

    /// Execute an IM Gateway remote operation.
    /// This is called by the worker when it receives a CommandKind::ImGateway command.
    pub async fn execute_im_gateway_op(
        &self,
        command: &RemoteCommand,
    ) -> Result<RemoteInvokeResponse> {
        let args_json = command.args_json.as_deref().unwrap_or("{}");

        let url = format!(
            "http://{}:{}/_bifrost/api/im-gateway/remote-execute",
            self.admin_host, self.admin_port
        );

        let resp = self
            .http
            .post(&url)
            .header("content-type", "application/json")
            .body(args_json.to_string())
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .send()
            .await
            .map_err(|e| BifrostError::Config(format!("im gateway request failed: {}", e)))?;

        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| BifrostError::Config(format!("im gateway response read failed: {}", e)))?;

        if status.is_success() {
            Ok(RemoteInvokeResponse {
                exit_code: 0,
                stdout: Some(body),
                ..Default::default()
            })
        } else {
            Ok(RemoteInvokeResponse {
                exit_code: 1,
                stderr: Some(body),
                ..Default::default()
            })
        }
    }
}

// PR#7b Gate 3: helper used at the streaming subscription dispatch point.
// Wiring into the actual subscribe handler is tracked in remote-large-output-plan.md.
#[allow(dead_code)]
pub(crate) fn enforce_allow_resume(
    allow_resume: bool,
    requested_from_offset: Option<u64>,
    policy_id: &str,
) -> Result<()> {
    match requested_from_offset {
        None => Ok(()),
        Some(_) if allow_resume => Ok(()),
        Some(off) => Err(BifrostError::Config(format!(
            "policy '{}' does not allow resume subscription (requested from_offset={})",
            policy_id, off
        ))),
    }
}

/// First 16 hex chars of sha256(path). Empty input => "?".
fn audit_path_hash(path: &str) -> String {
    if path.is_empty() {
        return "?".to_string();
    }
    use ring::digest::{Context, SHA256};
    let mut ctx = Context::new(&SHA256);
    ctx.update(path.as_bytes());
    let digest = ctx.finish();
    digest
        .as_ref()
        .iter()
        .take(8)
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// Extract `[file.xxx]` error code from a BifrostError display string.
/// Falls back to `"file.internal"`.
fn extract_file_error_code(msg: &str) -> String {
    if let Some(start) = msg.find("[file.") {
        let rest = &msg[start + 1..];
        if let Some(end) = rest.find(']') {
            return rest[..end].to_string();
        }
    }
    "file.internal".to_string()
}

/// Pull `bytes_written` (u64) and `sha256` (string) from a handler's JSON
/// result, if present. Both fields are optional across ops.
fn extract_audit_fields(json: &str) -> (Option<u64>, Option<String>) {
    let v: serde_json::Value = match serde_json::from_str(json) {
        Ok(v) => v,
        Err(_) => return (None, None),
    };
    let bytes = v
        .get("bytes_written")
        .and_then(|x| x.as_u64())
        .or_else(|| v.get("size").and_then(|x| x.as_u64()))
        .or_else(|| v.get("bytes").and_then(|x| x.as_u64()));
    let sha = v
        .get("sha256")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    (bytes, sha)
}

#[cfg(test)]
mod tests_core;
#[cfg(test)]
mod tests_coverage;
#[cfg(test)]
mod tests_dispatch;
#[cfg(test)]
mod tests_shell;
