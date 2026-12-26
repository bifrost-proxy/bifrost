use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tracing::{debug, warn};

use crate::im_gateway::owner_auth::{
    ActionClassificationInput, ApprovalCheckResponse, OWNER_APPROVAL_TOKEN_ENV,
    OWNER_APPROVAL_URL_ENV, SKIP_ACTION_FEEDBACK_REASON,
};

use super::ExternalCliRunRequest;

const HTTP_APPROVAL_CONNECT_TIMEOUT_SECS: u64 = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppServerApprovalRequest {
    pub method: String,
    pub tool_name: Option<String>,
    pub command: Option<String>,
    pub paths: Vec<String>,
    pub cwd: Option<String>,
    pub is_file_change: bool,
    pub raw_params: Value,
}

impl AppServerApprovalRequest {
    pub fn into_classification_input(
        self,
        workspace_roots: Vec<String>,
    ) -> ActionClassificationInput {
        ActionClassificationInput {
            tool_name: self.tool_name,
            command: self.command,
            paths: self.paths,
            cwd: self.cwd,
            workspace_roots,
            is_file_change: self.is_file_change,
            raw_summary: Some(self.method),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppServerApprovalDecision {
    Accept,
    /// Skip this risky action and let the Agent continue the remaining analysis/reply.
    Skip,
    Decline,
    DeclineAndStop,
}

pub type AppServerApprovalHandler = Arc<
    dyn Fn(
            AppServerApprovalRequest,
        ) -> Pin<Box<dyn Future<Output = AppServerApprovalDecision> + Send>>
        + Send
        + Sync,
>;

pub(super) fn is_app_server_approval_method(method: &str) -> bool {
    matches!(
        method,
        "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "execCommandApproval"
            | "applyPatchApproval"
            | "item/tool/requestApproval"
    )
}

pub(super) fn extract_approval_request_from_frame(
    method: &str,
    frame: &Value,
    default_work_dir: Option<&Path>,
) -> AppServerApprovalRequest {
    let params = frame.get("params").cloned().unwrap_or(Value::Null);
    let is_file_change = matches!(
        method,
        "item/fileChange/requestApproval" | "applyPatchApproval"
    );
    let tool_name = params
        .get("toolName")
        .or_else(|| params.get("tool_name"))
        .or_else(|| params.get("tool"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .or_else(|| {
            Some(if is_file_change {
                "fileChange".to_string()
            } else {
                "Bash".to_string()
            })
        });

    let command = extract_command(&params);
    let paths = extract_paths(&params);
    let cwd = params
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
        .or_else(|| default_work_dir.map(|p| p.display().to_string()));

    AppServerApprovalRequest {
        method: method.to_string(),
        tool_name,
        command,
        paths,
        cwd,
        is_file_change,
        raw_params: params,
    }
}

fn extract_command(params: &Value) -> Option<String> {
    for key in ["command", "commandLine", "command_line", "parsedCmd", "cmd"] {
        if let Some(val) = params.get(key) {
            if let Some(s) = val.as_str().map(str::trim).filter(|v| !v.is_empty()) {
                return Some(s.to_string());
            }
            if let Some(arr) = val.as_array() {
                let joined = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                if !joined.trim().is_empty() {
                    return Some(joined);
                }
            }
        }
    }
    if let Some(arr) = params.get("argv").and_then(Value::as_array) {
        let joined = arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.trim().is_empty() {
            return Some(joined);
        }
    }
    if let Some(item) = params.get("item") {
        if let Some(cmd) = extract_command(item) {
            return Some(cmd);
        }
    }
    None
}

fn extract_paths(params: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    for map_key in ["fileChanges", "file_changes", "changes"] {
        if let Some(obj) = params.get(map_key).and_then(Value::as_object) {
            for key in obj.keys() {
                let trimmed = key.trim();
                if !trimmed.is_empty() && !paths.contains(&trimmed.to_string()) {
                    paths.push(trimmed.to_string());
                }
            }
        } else if let Some(arr) = params.get(map_key).and_then(Value::as_array) {
            for item in arr {
                if let Some(path) = item
                    .get("path")
                    .or_else(|| item.get("filePath"))
                    .or_else(|| item.get("file_path"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    if !paths.contains(&path.to_string()) {
                        paths.push(path.to_string());
                    }
                }
            }
        }
    }
    for key in ["filePath", "file_path", "path", "grantRoot", "grant_root"] {
        if let Some(path) = params
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            if !paths.contains(&path.to_string()) {
                paths.push(path.to_string());
            }
        }
    }
    if let Some(arr) = params.get("paths").and_then(Value::as_array) {
        for item in arr {
            if let Some(path) = item.as_str().map(str::trim).filter(|v| !v.is_empty()) {
                if !paths.contains(&path.to_string()) {
                    paths.push(path.to_string());
                }
            }
        }
    }
    paths
}

pub(super) fn build_approval_jsonrpc_response(
    req_id: &Value,
    decision: AppServerApprovalDecision,
) -> Value {
    match decision {
        AppServerApprovalDecision::Accept => serde_json::json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "decision": "accept"
            }
        }),
        AppServerApprovalDecision::Skip => serde_json::json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "decision": "decline",
                "reason": SKIP_ACTION_FEEDBACK_REASON
            }
        }),
        AppServerApprovalDecision::Decline | AppServerApprovalDecision::DeclineAndStop => {
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "decision": "decline"
                }
            })
        }
    }
}

/// Resolve the effective approval handler for an app-server run:
/// 1. Explicit in-process `AppServerApprovalHandler` when supplied by caller.
/// 2. Authenticated HTTP bridge when `BIFROST_OWNER_APPROVAL_URL` and
///    `BIFROST_OWNER_APPROVAL_TOKEN` are present in `request.adapter_config.env`
///    (used seamlessly inside isolated `bifrost-runner` worker processes).
pub(super) fn resolve_effective_approval_handler(
    request: &ExternalCliRunRequest,
    explicit: Option<AppServerApprovalHandler>,
) -> Option<AppServerApprovalHandler> {
    if explicit.is_some() {
        return explicit;
    }
    let url = request
        .adapter_config
        .env
        .get(OWNER_APPROVAL_URL_ENV)
        .map(String::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())?
        .to_string();
    let token = request
        .adapter_config
        .env
        .get(OWNER_APPROVAL_TOKEN_ENV)
        .map(String::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())?
        .to_string();
    let workspace_roots = request.allow_work_dirs.clone();
    Some(build_http_approval_handler(url, token, workspace_roots))
}

pub fn build_http_approval_handler(
    url: String,
    bearer_token: String,
    workspace_roots: Vec<String>,
) -> AppServerApprovalHandler {
    // No total request timeout: Owner approval waits indefinitely by default
    // until Owner clicks a card button or the turn is explicitly stopped/cancelled.
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(HTTP_APPROVAL_CONNECT_TIMEOUT_SECS))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    Arc::new(move |req: AppServerApprovalRequest| {
        let client = client.clone();
        let url = url.clone();
        let token = bearer_token.clone();
        let roots = workspace_roots.clone();
        Box::pin(async move {
            let payload = req.into_classification_input(roots);
            debug!(
                tool = ?payload.tool_name,
                is_file_change = payload.is_file_change,
                "forwarding app-server approval request to internal owner-approval endpoint"
            );
            let resp = match client
                .post(&url)
                .header("Authorization", format!("Bearer {token}"))
                .json(&payload)
                .send()
                .await
            {
                Ok(r) => r,
                Err(error) => {
                    warn!(error = %error, "owner-approval HTTP check failed; failing closed");
                    return AppServerApprovalDecision::Decline;
                }
            };
            if !resp.status().is_success() {
                warn!(
                    status = %resp.status(),
                    "owner-approval HTTP check returned non-success; failing closed"
                );
                return AppServerApprovalDecision::Decline;
            }
            match resp.json::<ApprovalCheckResponse>().await {
                Ok(body) if body.allowed => AppServerApprovalDecision::Accept,
                Ok(body) if body.stop_turn => AppServerApprovalDecision::DeclineAndStop,
                Ok(body) if body.skipped || body.decision == "skip" => {
                    AppServerApprovalDecision::Skip
                }
                Ok(_) => AppServerApprovalDecision::Decline,
                Err(error) => {
                    warn!(error = %error, "failed to parse owner-approval HTTP response; failing closed");
                    AppServerApprovalDecision::Decline
                }
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_server_owner_approval_extracts_command_and_file_change_frames() {
        assert!(is_app_server_approval_method(
            "item/commandExecution/requestApproval"
        ));
        assert!(is_app_server_approval_method(
            "item/fileChange/requestApproval"
        ));
        assert!(is_app_server_approval_method("execCommandApproval"));
        assert!(is_app_server_approval_method("applyPatchApproval"));
        assert!(!is_app_server_approval_method("item/tool/requestUserInput"));

        let cmd_frame = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "item/commandExecution/requestApproval",
            "params": {
                "command": ["cargo", "test", "--lib"],
                "cwd": "/tmp/ws"
            }
        });
        let parsed = extract_approval_request_from_frame(
            "item/commandExecution/requestApproval",
            &cmd_frame,
            None,
        );
        assert_eq!(parsed.command.as_deref(), Some("cargo test --lib"));
        assert_eq!(parsed.cwd.as_deref(), Some("/tmp/ws"));
        assert!(!parsed.is_file_change);

        let file_frame = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 43,
            "method": "item/fileChange/requestApproval",
            "params": {
                "fileChanges": {
                    "/tmp/ws/src/main.rs": { "type": "update" }
                }
            }
        });
        let parsed_file = extract_approval_request_from_frame(
            "item/fileChange/requestApproval",
            &file_frame,
            Some(Path::new("/tmp/ws")),
        );
        assert!(parsed_file.is_file_change);
        assert_eq!(parsed_file.paths, vec!["/tmp/ws/src/main.rs"]);
        assert_eq!(parsed_file.cwd.as_deref(), Some("/tmp/ws"));

        assert_eq!(
            build_approval_jsonrpc_response(
                &serde_json::json!(42),
                AppServerApprovalDecision::Accept
            )["result"]["decision"],
            "accept"
        );
        assert_eq!(
            build_approval_jsonrpc_response(
                &serde_json::json!(42),
                AppServerApprovalDecision::Skip
            )["result"]["decision"],
            "decline"
        );
        assert_eq!(
            build_approval_jsonrpc_response(
                &serde_json::json!(42),
                AppServerApprovalDecision::Skip
            )["result"]["reason"],
            SKIP_ACTION_FEEDBACK_REASON
        );
        assert_eq!(
            build_approval_jsonrpc_response(
                &serde_json::json!(42),
                AppServerApprovalDecision::DeclineAndStop
            )["result"]["decision"],
            "decline"
        );

        // Cover string command, argv, nested item, array fileChanges, filePath, and paths
        let argv_frame = serde_json::json!({
            "params": { "argv": ["ls", "-la"], "filePath": "/tmp/a.rs", "paths": ["/tmp/b.rs"] }
        });
        let p_argv = extract_approval_request_from_frame("execCommandApproval", &argv_frame, None);
        assert_eq!(p_argv.command.as_deref(), Some("ls -la"));
        assert_eq!(p_argv.paths, vec!["/tmp/a.rs", "/tmp/b.rs"]);

        let nested_frame = serde_json::json!({
            "params": {
                "item": { "command": "git diff" },
                "changes": [{ "path": "src/a.rs" }, { "filePath": "src/b.rs" }]
            }
        });
        let p_nested =
            extract_approval_request_from_frame("applyPatchApproval", &nested_frame, None);
        assert_eq!(p_nested.command.as_deref(), Some("git diff"));
        assert_eq!(p_nested.paths, vec!["src/a.rs", "src/b.rs"]);
    }

    #[tokio::test]
    async fn app_server_owner_approval_http_handler_maps_allow_deny_stop_and_errors_fail_closed() {
        use http_body_util::Full;
        use hyper::body::Bytes;
        use hyper::server::conn::http1;
        use hyper::service::service_fn;
        use hyper::{Request, Response, StatusCode};
        use hyper_util::rt::TokioIo;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(|req: Request<hyper::body::Incoming>| async move {
                                let auth = req
                                    .headers()
                                    .get("authorization")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("")
                                    .to_string();
                                let (status, body) = match auth.as_str() {
                                    "Bearer allow" => (
                                        StatusCode::OK,
                                        serde_json::json!({
                                            "decision": "allow",
                                            "allowed": true,
                                            "stopTurn": false,
                                            "riskTier": "public_read",
                                            "actionPattern": "read",
                                            "reason": "ok"
                                        })
                                        .to_string(),
                                    ),
                                    "Bearer deny" => (
                                        StatusCode::OK,
                                        serde_json::json!({
                                            "decision": "deny",
                                            "allowed": false,
                                            "stopTurn": false,
                                            "riskTier": "write",
                                            "actionPattern": "cmd:x",
                                            "reason": "denied"
                                        })
                                        .to_string(),
                                    ),
                                    "Bearer skip" => (
                                        StatusCode::OK,
                                        serde_json::json!({
                                            "decision": "skip",
                                            "allowed": false,
                                            "skipped": true,
                                            "stopTurn": false,
                                            "riskTier": "write",
                                            "actionPattern": "cmd:x",
                                            "reason": SKIP_ACTION_FEEDBACK_REASON
                                        })
                                        .to_string(),
                                    ),
                                    "Bearer stop" => (
                                        StatusCode::OK,
                                        serde_json::json!({
                                            "decision": "deny_and_stop",
                                            "allowed": false,
                                            "stopTurn": true,
                                            "riskTier": "critical_sensitive",
                                            "actionPattern": "critical",
                                            "reason": "stop"
                                        })
                                        .to_string(),
                                    ),
                                    "Bearer badjson" => (StatusCode::OK, "not-json".to_string()),
                                    _ => (StatusCode::UNAUTHORIZED, "{}".to_string()),
                                };
                                Ok::<_, hyper::Error>(
                                    Response::builder()
                                        .status(status)
                                        .header("Content-Type", "application/json")
                                        .body(Full::new(Bytes::from(body)))
                                        .unwrap(),
                                )
                            }),
                        )
                        .await;
                });
            }
        });

        let url = format!("http://127.0.0.1:{}/check", addr.port());
        let sample_req = || AppServerApprovalRequest {
            method: "item/commandExecution/requestApproval".to_string(),
            tool_name: Some("Bash".to_string()),
            command: Some("git status".to_string()),
            paths: Vec::new(),
            cwd: None,
            is_file_change: false,
            raw_params: Value::Null,
        };

        let mut run_req = ExternalCliRunRequest {
            message: "hi".to_string(),
            images: Vec::new(),
            files: Vec::new(),
            operation: "chat".to_string(),
            params: Value::Null,
            provider_id: None,
            runner_id: None,
            session_key: None,
            runtime: "external_cli".to_string(),
            adapter: "codex".to_string(),
            work_dir: None,
            instructions: None,
            adapter_config: Default::default(),
            allow_work_dirs: Vec::new(),
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
        };
        assert!(resolve_effective_approval_handler(&run_req, None).is_none());

        run_req
            .adapter_config
            .env
            .insert(OWNER_APPROVAL_URL_ENV.to_string(), url.clone());
        run_req
            .adapter_config
            .env
            .insert(OWNER_APPROVAL_TOKEN_ENV.to_string(), "allow".to_string());
        let h_allow = resolve_effective_approval_handler(&run_req, None).expect("http handler");
        assert_eq!(
            (h_allow)(sample_req()).await,
            AppServerApprovalDecision::Accept
        );

        let h_deny = build_http_approval_handler(url.clone(), "deny".to_string(), Vec::new());
        assert_eq!(
            (h_deny)(sample_req()).await,
            AppServerApprovalDecision::Decline
        );

        let h_skip = build_http_approval_handler(url.clone(), "skip".to_string(), Vec::new());
        assert_eq!(
            (h_skip)(sample_req()).await,
            AppServerApprovalDecision::Skip
        );

        let h_stop = build_http_approval_handler(url.clone(), "stop".to_string(), Vec::new());
        assert_eq!(
            (h_stop)(sample_req()).await,
            AppServerApprovalDecision::DeclineAndStop
        );

        let h_unauth = build_http_approval_handler(url.clone(), "other".to_string(), Vec::new());
        assert_eq!(
            (h_unauth)(sample_req()).await,
            AppServerApprovalDecision::Decline
        );

        let h_badjson = build_http_approval_handler(url, "badjson".to_string(), Vec::new());
        assert_eq!(
            (h_badjson)(sample_req()).await,
            AppServerApprovalDecision::Decline
        );

        let h_unreachable = build_http_approval_handler(
            "http://127.0.0.1:1/nope".to_string(),
            "allow".to_string(),
            Vec::new(),
        );
        assert_eq!(
            (h_unreachable)(sample_req()).await,
            AppServerApprovalDecision::Decline
        );
    }
}
