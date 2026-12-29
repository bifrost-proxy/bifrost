mod permission_jobs;

use std::path::PathBuf;
use std::sync::Arc;

use bifrost_automation::config::{AutomationConfig, AutomationError};
use bifrost_automation::policy::AutomationScope;
use bifrost_automation::{AutomationManager, SharedAutomationManager};
use http_body_util::BodyExt;
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::handlers::{error_response, json_response, method_not_allowed, BoxBody};

const MAX_CACHED_MANAGERS: usize = 16;

static SHARED_AUTOMATION: Mutex<Vec<(PathBuf, SharedAutomationManager)>> = Mutex::new(Vec::new());

/// Returns a process-shared [`AutomationManager`] synchronized with the active
/// `bifrost_storage::data_dir()`.
pub fn shared_automation_manager(proxy_port: Option<u16>) -> SharedAutomationManager {
    shared_automation_manager_for_dir(bifrost_storage::data_dir(), proxy_port)
}

fn shared_automation_manager_for_dir(
    dir: PathBuf,
    proxy_port: Option<u16>,
) -> SharedAutomationManager {
    let mut guard = SHARED_AUTOMATION.lock();
    if let Some((_, manager)) = guard.iter().find(|(cached_dir, _)| *cached_dir == dir) {
        return manager.clone();
    }
    let manager = Arc::new(AutomationManager::new(dir.clone(), proxy_port));
    manager.retain_cua_helper();
    if guard.len() >= MAX_CACHED_MANAGERS {
        guard.remove(0);
    }
    guard.push((dir, manager.clone()));
    manager
}

// Helper RPC, signing and Launch Services are synchronous. Never run them
// on an async worker shared with the proxy or other admin connections.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, AutomationError> + Send + 'static,
) -> Result<T, AutomationError> {
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| {
        Err(AutomationError::ComputerUse(format!(
            "Helper task failed: {e}"
        )))
    })
}

pub async fn handle_remote_automation(
    req: Request<Incoming>,
    sub_path: &str,
    proxy_port: Option<u16>,
) -> Response<BoxBody> {
    let manager = shared_automation_manager(proxy_port);
    handle_remote_automation_with_manager(req, sub_path, manager).await
}

pub async fn handle_remote_automation_with_manager(
    req: Request<Incoming>,
    sub_path: &str,
    manager: SharedAutomationManager,
) -> Response<BoxBody> {
    let sub = sub_path
        .strip_prefix("/automation")
        .unwrap_or(sub_path)
        .trim_end_matches('/');

    match (req.method(), sub) {
        (&Method::GET, "" | "/status") => {
            let report = manager.status_report().await;
            json_response(&report)
        }
        (&Method::GET, "/config") => json_response(&manager.reload_config()),
        (&Method::PUT, "/config") => {
            let cfg: AutomationConfig = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match manager.update_config(cfg) {
                Ok(saved) => json_response(&saved),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/permissions/open") => {
            let body = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            permission_jobs::open(manager, body).await
        }
        (&Method::GET, "/permissions/result") => {
            permission_jobs::result(manager.data_dir(), req.uri().query().unwrap_or_default())
        }
        (&Method::POST, "/abort") => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct AbortBody {
                reset: bool,
                reason: Option<String>,
            }
            let body: AbortBody = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match blocking(move || {
                Ok(if body.reset {
                    manager.reset_abort()
                } else {
                    manager
                        .trigger_abort(body.reason.unwrap_or_else(|| "stopped via UI".to_string()))
                })
            })
            .await
            {
                Ok(status) => json_response(&status),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/approvals") => {
            #[derive(Deserialize)]
            struct ApprovalBody {
                app: String,
                decision: String,
            }
            let body: ApprovalBody = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let result = match body.decision.trim().to_ascii_lowercase().as_str() {
                "always" => manager.execute_computer(
                    "approve_app",
                    &json!({ "app": body.app, "mode": "always" }),
                    AutomationScope::Control,
                ),
                "session" => manager.execute_computer(
                    "approve_app",
                    &json!({ "app": body.app, "mode": "session" }),
                    AutomationScope::Control,
                ),
                "deny" => manager.execute_computer(
                    "deny_app",
                    &json!({ "app": body.app }),
                    AutomationScope::Control,
                ),
                "clear" => manager.execute_computer(
                    "clear_app_approval",
                    &json!({ "app": body.app }),
                    AutomationScope::Control,
                ),
                other => {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!(
                            "Invalid approval decision '{other}': expected one of always, session, deny, clear"
                        ),
                    );
                }
            };
            match result {
                Ok(data) => json_response(&json!({ "success": true, "data": data })),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/computer") => {
            #[derive(Deserialize)]
            struct OpBody {
                command: String,
                #[serde(default)]
                args: Value,
            }
            let body: OpBody = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let args = if body.args.is_null() {
                json!({})
            } else {
                body.args
            };
            match blocking(move || {
                manager.execute_computer(&body.command, &args, AutomationScope::Control)
            })
            .await
            {
                Ok(data) => json_response(&json!({ "success": true, "data": data })),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/browser") => {
            #[derive(Deserialize)]
            struct OpBody {
                command: String,
                #[serde(default)]
                args: Value,
            }
            let body: OpBody = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let args = if body.args.is_null() {
                json!({})
            } else {
                body.args
            };
            match manager
                .execute_browser(&body.command, &args, AutomationScope::Control)
                .await
            {
                Ok(data) => json_response(&json!({ "success": true, "data": data })),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/extension/install") => {
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bifrost"));
            match manager.install_local_extension(&exe) {
                Ok(data) => json_response(&json!({ "success": true, "data": data })),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/extension/codex-compat") => {
            #[derive(Deserialize)]
            struct CompatBody {
                enable: bool,
            }
            let body: CompatBody = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bifrost"));
            match manager.set_codex_compat_bridge(body.enable, &exe) {
                Ok(data) => json_response(&json!({ "success": true, "data": data })),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/extension/open-dir") => match manager.open_extension_dir() {
            Ok(path) => json_response(&json!({ "success": true, "opened_path": path })),
            Err(e) => automation_error_response(&e),
        },
        (&Method::POST, "/repl") => {
            let body: Value = match read_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match manager
                .execute_repl(&body, AutomationScope::Control, AutomationScope::Control)
                .await
            {
                Ok(data) => json_response(&json!({ "success": true, "data": data })),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::GET, "/repl/docs") => {
            let topic = req.uri().query().and_then(|q| {
                url::form_urlencoded::parse(q.as_bytes())
                    .find(|(k, _)| k == "topic")
                    .map(|(_, v)| v.into_owned())
            });
            let docs = manager.repl_docs(
                topic.as_deref(),
                AutomationScope::Control,
                AutomationScope::Control,
            );
            json_response(&docs)
        }
        (&Method::GET, "/helper/status") => {
            match blocking(move || {
                Ok(
                    bifrost_automation::computer::helper_protocol::probe_cua_helper_status(
                        manager.data_dir(),
                    ),
                )
            })
            .await
            {
                Ok(status) => json_response(&status),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/helper/install" | "/helper/launch") => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct HelperInstallBody {
                force: bool,
            }
            let install = sub == "/helper/install";
            let force = if install {
                match read_optional_json_body::<HelperInstallBody>(req).await {
                    Ok(body) => body.force,
                    Err(resp) => return resp,
                }
            } else {
                false
            };
            match blocking(move || {
                use bifrost_automation::computer::helper_protocol;
                if install {
                    helper_protocol::ensure_cua_helper_app(
                        manager.data_dir(),
                        &std::env::current_exe()?,
                        false,
                        force,
                    )
                } else {
                    helper_protocol::launch_cua_helper_app(manager.data_dir())
                }
            })
            .await
            {
                Ok(data) => json_response(&json!({"success":true,"data":data})),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::GET, "/agents") => {
            let agents = bifrost_automation::agent_mcp::probe_local_agents();
            let detected_count = agents.iter().filter(|a| a.detected).count();
            let registered_count = agents.iter().filter(|a| a.registered).count();
            json_response(&json!({
                "agents": agents,
                "detected_count": detected_count,
                "registered_count": registered_count,
            }))
        }
        (&Method::POST, "/agents/register") => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct RegisterAgentsBody {
                agents: Vec<String>,
                mode: Option<String>,
                dry_run: bool,
            }
            let body: RegisterAgentsBody = match read_optional_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let (selected, explicit_selection) =
                match bifrost_automation::agent_mcp::parse_agent_selectors(&body.agents) {
                    Ok(v) => v,
                    Err(e) => return automation_error_response(&e),
                };
            let mode = body.mode.unwrap_or_else(|| {
                bifrost_automation::agent_mcp::DEFAULT_AGENT_MCP_MODE.to_string()
            });
            let options = bifrost_automation::agent_mcp::AgentMcpApplyOptions {
                agents: selected,
                explicit_selection,
                mode,
                bifrost_bin: bifrost_automation::agent_mcp::default_bifrost_bin(),
                uninstall: false,
                dry_run: body.dry_run,
            };
            match bifrost_automation::agent_mcp::apply_agent_mcp(&options) {
                Ok(report) => json_response(&json!({ "success": true, "data": report })),
                Err(e) => automation_error_response(&e),
            }
        }
        (&Method::POST, "/agents/uninstall") => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct UninstallAgentsBody {
                agents: Vec<String>,
                dry_run: bool,
            }
            let body: UninstallAgentsBody = match read_optional_json_body(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let (selected, explicit_selection) =
                match bifrost_automation::agent_mcp::parse_agent_selectors(&body.agents) {
                    Ok(v) => v,
                    Err(e) => return automation_error_response(&e),
                };
            let options = bifrost_automation::agent_mcp::AgentMcpApplyOptions {
                agents: selected,
                explicit_selection,
                mode: bifrost_automation::agent_mcp::DEFAULT_AGENT_MCP_MODE.to_string(),
                bifrost_bin: bifrost_automation::agent_mcp::default_bifrost_bin(),
                uninstall: true,
                dry_run: body.dry_run,
            };
            match bifrost_automation::agent_mcp::apply_agent_mcp(&options) {
                Ok(report) => json_response(&json!({ "success": true, "data": report })),
                Err(e) => automation_error_response(&e),
            }
        }
        (
            _,
            ""
            | "/status"
            | "/config"
            | "/permissions/open"
            | "/permissions/result"
            | "/abort"
            | "/approvals"
            | "/computer"
            | "/browser"
            | "/extension/install"
            | "/extension/codex-compat"
            | "/extension/open-dir"
            | "/repl"
            | "/repl/docs"
            | "/helper/status"
            | "/helper/install"
            | "/helper/launch"
            | "/agents"
            | "/agents/register"
            | "/agents/uninstall",
        ) => method_not_allowed(),
        _ => error_response(
            StatusCode::NOT_FOUND,
            "Remote automation endpoint not found",
        ),
    }
}

async fn read_json_body<T: serde::de::DeserializeOwned>(
    req: Request<Incoming>,
) -> std::result::Result<T, Response<BoxBody>> {
    let bytes = req.collect().await.map_err(|e| {
        error_response(
            StatusCode::BAD_REQUEST,
            &format!("Failed to read request body: {e}"),
        )
    })?;
    serde_json::from_slice(&bytes.to_bytes()).map_err(|e| {
        error_response(
            StatusCode::BAD_REQUEST,
            &format!("Invalid request body: {e}"),
        )
    })
}

async fn read_optional_json_body<T: serde::de::DeserializeOwned + Default>(
    req: Request<Incoming>,
) -> std::result::Result<T, Response<BoxBody>> {
    let bytes = req.collect().await.map_err(|e| {
        error_response(
            StatusCode::BAD_REQUEST,
            &format!("Failed to read request body: {e}"),
        )
    })?;
    let raw = bytes.to_bytes();
    if raw.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice(&raw).map_err(|e| {
        error_response(
            StatusCode::BAD_REQUEST,
            &format!("Invalid request body: {e}"),
        )
    })
}

fn automation_error_response(err: &AutomationError) -> Response<BoxBody> {
    let structured = err.to_structured();
    let status = StatusCode::from_u16(structured.http_status_code())
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut body = structured.to_json_value();
    if let Some(obj) = body.as_object_mut() {
        obj.insert("success".to_string(), json!(false));
        obj.insert("error".to_string(), json!(structured.message));
    }
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(crate::handlers::full_body(body.to_string()))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use hyper::body::Bytes;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tempfile::tempdir;
    use tokio::net::TcpListener;

    async fn send_raw_test_req(
        manager: SharedAutomationManager,
        method: Method,
        sub_path: &str,
        raw_body: Bytes,
    ) -> (StatusCode, Value) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let path_owned = sub_path.split('?').next().unwrap().to_string();

        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(move |req| {
                            let mgr = manager.clone();
                            let p = path_owned.clone();
                            async move {
                                Ok::<_, hyper::Error>(
                                    handle_remote_automation_with_manager(req, &p, mgr).await,
                                )
                            }
                        }),
                    )
                    .await;
            }
        });

        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let req = Request::builder()
            .method(method)
            .uri(sub_path)
            .header("host", "127.0.0.1")
            .header("content-type", "application/json")
            .body(Full::new(raw_body))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    async fn send_test_req(
        manager: SharedAutomationManager,
        method: Method,
        sub_path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let payload = body.map(|v| Bytes::from(v.to_string())).unwrap_or_default();
        send_raw_test_req(manager, method, sub_path, payload).await
    }

    static TEST_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct ScopedEnvVar {
        key: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl ScopedEnvVar {
        fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
            let previous = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, previous }
        }
    }

    impl Drop for ScopedEnvVar {
        fn drop(&mut self) {
            if let Some(prev) = &self.previous {
                std::env::set_var(self.key, prev);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_blocking_work_cannot_take_down_the_admin_worker() {
        let err = blocking::<()>(|| panic!("simulated helper worker panic"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Helper task failed"));
        assert_eq!(blocking(|| Ok(42)).await.unwrap(), 42);
    }

    #[tokio::test]
    async fn background_permission_jobs_are_scoped_and_return_results() {
        let _lock = TEST_ENV_LOCK.lock().await;
        let _dry = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
        let tmp = tempdir().unwrap();
        let mgr = Arc::new(AutomationManager::new(tmp.path().into(), None));
        let path = "/automation/permissions/open";
        let (method, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/permissions/result",
            None,
        )
        .await;
        assert_eq!(method, StatusCode::METHOD_NOT_ALLOWED);
        let invalid = json!({"background":true,"permission_id":"invalid"});
        assert_eq!(
            send_test_req(mgr.clone(), Method::POST, path, Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        for only in [false, true] {
            let req =
                json!({"background":true,"permission_id":"accessibility","settings_only":only});
            let (status, body) = send_test_req(mgr.clone(), Method::POST, path, Some(req)).await;
            assert_eq!(status, StatusCode::ACCEPTED);
            let result = format!(
                "/automation/permissions/result?request_id={}",
                body["request_id"].as_str().unwrap()
            );
            let (status, complete) =
                tokio::time::timeout(std::time::Duration::from_secs(3), async {
                    loop {
                        let response = send_test_req(mgr.clone(), Method::GET, &result, None).await;
                        if response.0 != StatusCode::ACCEPTED {
                            break response;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
            assert_eq!(status, StatusCode::OK);
            assert_eq!(complete["success"], true);
            assert_eq!(complete["permission_id"], "accessibility");
            let other = Arc::new(AutomationManager::new(tmp.path().join("other"), None));
            assert_eq!(
                send_test_req(other, Method::GET, &result, None).await.0,
                StatusCode::NOT_FOUND
            );
        }
    }

    #[tokio::test]
    async fn automation_admin_endpoints_work_end_to_end() {
        let _env_lock = TEST_ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let mgr = Arc::new(AutomationManager::new(dir.path().to_path_buf(), Some(9900)));

        let (st, body) = send_test_req(mgr.clone(), Method::GET, "/automation/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(body["config"]["computer_use"]["enabled"], true);

        let (st, mut cfg) =
            send_test_req(mgr.clone(), Method::GET, "/automation/config", None).await;
        assert_eq!(st, StatusCode::OK);
        cfg["onboarding"]["dismissed"] = json!(true);
        let (st, saved) =
            send_test_req(mgr.clone(), Method::PUT, "/automation/config", Some(cfg)).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(saved["onboarding"]["dismissed"], true);

        let opened = {
            let _dry = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
            send_test_req(
                mgr.clone(),
                Method::POST,
                "/automation/permissions/open",
                Some(json!({ "permission_id": "accessibility" })),
            )
            .await
        };
        assert_eq!(opened.0, StatusCode::OK);
        assert_eq!(opened.1["success"], true);
        let expected_target = if cfg!(target_os = "macos") {
            "helper"
        } else {
            "local"
        };
        assert_eq!(opened.1["target"], expected_target);

        let opened_auto = {
            let _dry = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
            send_test_req(
                mgr.clone(),
                Method::POST,
                "/automation/permissions/open",
                Some(json!({ "permission_id": "automation", "target": "local" })),
            )
            .await
        };
        assert_eq!(opened_auto.0, StatusCode::OK);
        assert_eq!(opened_auto.1["target"], expected_target);

        let (st_helper_missing, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/permissions/open",
            Some(json!({ "permission_id": "automation", "target": "helper" })),
        )
        .await;
        assert_eq!(st_helper_missing, StatusCode::NOT_FOUND);

        let (st_bad_target, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/permissions/open",
            Some(json!({ "permission_id": "automation", "target": "invalid" })),
        )
        .await;
        assert_eq!(st_bad_target, StatusCode::BAD_REQUEST);

        let (st, abort_on) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/abort",
            Some(json!({ "reason": "stop now" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(abort_on["aborted"], true);

        let (st, abort_off) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/abort",
            Some(json!({ "reset": true })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(abort_off["aborted"], false);

        let (st, comp) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/computer",
            Some(json!({ "command": "status", "args": {} })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(comp["success"], true);

        let (st, brow) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/browser",
            Some(json!({ "command": "status", "args": {} })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(brow["success"], true);

        let (st, _) = send_test_req(mgr.clone(), Method::DELETE, "/automation/status", None).await;
        assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);

        let (st, _) = send_test_req(mgr, Method::GET, "/automation/unknown", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn automation_extension_endpoints_are_isolated_and_work() {
        let _env_lock = TEST_ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let native_hosts_dir = dir.path().join("native-messaging-hosts");
        std::fs::create_dir_all(&native_hosts_dir).unwrap();

        let _native_guard = ScopedEnvVar::set(
            "BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE",
            native_hosts_dir.as_os_str(),
        );
        let _dry_open_guard = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");

        let mgr = Arc::new(AutomationManager::new(
            dir.path().to_path_buf(),
            Some(18888),
        ));

        let (st, install_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/extension/install",
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(install_body["success"], true);
        assert!(install_body["data"]["extension_dir"]
            .as_str()
            .unwrap_or_default()
            .ends_with("browser-extension"));
        assert!(!install_body["data"]["registered_manifests"]
            .as_array()
            .unwrap()
            .is_empty());

        let (st, status_body) =
            send_test_req(mgr.clone(), Method::GET, "/automation/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            status_body["browser"]["extension"]["bifrost_extension_extracted"],
            true
        );
        assert_eq!(
            status_body["browser"]["extension"]["bifrost_native_host_registered"],
            true
        );

        let (st, open_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/extension/open-dir",
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(open_body["success"], true);
        assert!(open_body["opened_path"]
            .as_str()
            .unwrap_or_default()
            .ends_with("browser-extension"));

        let (st, compat_on) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/extension/codex-compat",
            Some(json!({ "enable": true })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(compat_on["success"], true);
        assert_eq!(compat_on["data"]["enabled"], true);

        let (st, compat_off) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/extension/codex-compat",
            Some(json!({ "enable": false })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(compat_off["success"], true);
        assert_eq!(compat_off["data"]["enabled"], false);

        let (st, _) = send_test_req(
            mgr.clone(),
            Method::GET,
            "/automation/extension/install",
            None,
        )
        .await;
        assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn automation_error_response_maps_every_variant() {
        let cases = [
            (
                AutomationError::InvalidArgument("bad".into()),
                StatusCode::BAD_REQUEST,
            ),
            (
                AutomationError::PermissionDenied("perm".into()),
                StatusCode::FORBIDDEN,
            ),
            (
                AutomationError::PolicyDenied("pol".into()),
                StatusCode::FORBIDDEN,
            ),
            (
                AutomationError::NotFound("missing".into()),
                StatusCode::NOT_FOUND,
            ),
            (AutomationError::Aborted("esc".into()), StatusCode::CONFLICT),
            (
                AutomationError::Unsupported("os".into()),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                AutomationError::ComputerUse("cua".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                AutomationError::BrowserCdp("cdp".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                AutomationError::Io(std::io::Error::other("io")),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                AutomationError::Json(serde_json::from_str::<Value>("{bad").unwrap_err()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
        ];

        for (err, expected_status) in cases {
            let resp = automation_error_response(&err);
            assert_eq!(resp.status(), expected_status, "mismatch for {err}");
        }
    }

    #[tokio::test]
    async fn automation_admin_invalid_json_null_args_and_error_paths() {
        let _env_lock = TEST_ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let native_hosts_dir = dir.path().join("native-hosts");
        std::fs::create_dir_all(&native_hosts_dir).unwrap();
        let _native_guard = ScopedEnvVar::set(
            "BIFROST_NATIVE_MESSAGING_DIR_OVERRIDE",
            native_hosts_dir.as_os_str(),
        );
        let _dry_open_guard = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");

        let mgr = Arc::new(AutomationManager::new(
            dir.path().to_path_buf(),
            Some(18889),
        ));
        let bad_json = Bytes::from_static(b"{not-valid-json");

        // Invalid JSON body -> 400 Bad Request on every JSON-accepting endpoint.
        for (method, path) in [
            (Method::PUT, "/automation/config"),
            (Method::POST, "/automation/permissions/open"),
            (Method::POST, "/automation/abort"),
            (Method::POST, "/automation/approvals"),
            (Method::POST, "/automation/computer"),
            (Method::POST, "/automation/browser"),
            (Method::POST, "/automation/extension/codex-compat"),
        ] {
            let (st, _) = send_raw_test_req(mgr.clone(), method, path, bad_json.clone()).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "expected 400 for {path}");
        }

        // Empty subpath & trailing slash hit status.
        let (st, _) = send_test_req(mgr.clone(), Method::GET, "/automation", None).await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = send_test_req(mgr.clone(), Method::GET, "/automation/status/", None).await;
        assert_eq!(st, StatusCode::OK);

        // Default reason when POST /abort receives `{}`.
        let (st, ab) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/abort",
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ab["aborted"], true);
        assert_eq!(ab["reason"], "stopped via UI");
        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/abort",
            Some(json!({ "reset": true })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Null/omitted args default to `{}` on /computer and /browser; unknown ops return error.
        let (st, comp_ok) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/computer",
            Some(json!({ "command": "status" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(comp_ok["success"], true);

        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/computer",
            Some(json!({ "command": "approve_app", "args": {} })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/computer",
            Some(json!({ "command": "no_such_op", "args": { "app": "Notes" } })),
        )
        .await;
        assert_eq!(body["success"], false);
        // macOS dispatches to the helper before validating the operation.
        // The isolated test directory has no helper endpoint.
        #[cfg(target_os = "macos")]
        match body["error_code"].as_str() {
            Some("SCREEN_LOCKED") => assert_eq!(st, StatusCode::FORBIDDEN),
            Some("HELPER_NOT_RUNNING") => assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE),
            _ => panic!("unexpected computer error {st}: {body}"),
        }
        #[cfg(not(target_os = "macos"))]
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");

        let (st, brow_ok) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/browser",
            Some(json!({ "command": "status", "args": null })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(brow_ok["success"], true);

        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/browser",
            Some(json!({ "command": "no_such_op", "args": {} })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Invalid permission_id -> 400.
        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/permissions/open",
            Some(json!({ "permission_id": "invalid_perm" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // IO error paths when data_dir is actually a regular file (cannot create subdirs/files).
        let blocking_file = dir.path().join("not_a_dir");
        std::fs::write(&blocking_file, b"file").unwrap();
        let bad_mgr = Arc::new(AutomationManager::new(blocking_file, None));

        let (st, _) = send_test_req(
            bad_mgr.clone(),
            Method::PUT,
            "/automation/config",
            Some(serde_json::to_value(AutomationConfig::default()).unwrap()),
        )
        .await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);

        let (st, _) = send_test_req(
            bad_mgr.clone(),
            Method::POST,
            "/automation/extension/install",
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);

        let (st, _) = send_test_req(
            bad_mgr.clone(),
            Method::POST,
            "/automation/extension/codex-compat",
            Some(json!({ "enable": true })),
        )
        .await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);

        let (st, _) = send_test_req(
            bad_mgr,
            Method::POST,
            "/automation/extension/open-dir",
            Some(json!({})),
        )
        .await;
        assert_eq!(st, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn shared_automation_manager_caches_and_reloads_on_data_dir_change() {
        let _env_lock = TEST_ENV_LOCK.lock().await;
        let dir_a = tempdir().unwrap();
        let dir_b = tempdir().unwrap();

        let m1 = shared_automation_manager_for_dir(dir_a.path().to_path_buf(), Some(18890));
        let m2 = shared_automation_manager_for_dir(dir_a.path().to_path_buf(), Some(18890));
        assert!(Arc::ptr_eq(&m1, &m2));
        assert_eq!(m1.data_dir(), dir_a.path());

        // Switching directory forces shared_automation_manager_for_dir to rebuild.
        let m3 = shared_automation_manager_for_dir(dir_b.path().to_path_buf(), Some(18891));
        assert!(!Arc::ptr_eq(&m1, &m3));
        assert_eq!(m3.data_dir(), dir_b.path());

        // Exercise top-level handle_remote_automation entrypoint (uses active data_dir).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(
                        TokioIo::new(stream),
                        service_fn(|req| async move {
                            Ok::<_, hyper::Error>(
                                handle_remote_automation(req, "/automation/config", Some(18890))
                                    .await,
                            )
                        }),
                    )
                    .await;
            }
        });
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .header("host", "127.0.0.1")
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn automation_approvals_endpoint_handles_all_decisions_and_errors() {
        let dir = tempdir().unwrap();
        let mgr = Arc::new(AutomationManager::new(
            dir.path().to_path_buf(),
            Some(18892),
        ));

        let (st, always_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/approvals",
            Some(json!({ "app": "Safari", "decision": "always" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(always_body["success"], true);

        let (st, session_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/approvals",
            Some(json!({ "app": "Notes", "decision": "session" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(session_body["success"], true);

        let (st, deny_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/approvals",
            Some(json!({ "app": "Mail", "decision": "deny" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(deny_body["success"], true);

        let (st, clear_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/approvals",
            Some(json!({ "app": "Mail", "decision": "clear" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(clear_body["success"], true);

        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/approvals",
            Some(json!({ "app": "Safari", "decision": "unknown_decision" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _) = send_raw_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/approvals",
            Bytes::from_static(b"{invalid-json"),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _) = send_test_req(mgr.clone(), Method::GET, "/automation/approvals", None).await;
        assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);

        // Live pending approval lifecycle: enable require_app_approval -> unapproved call records pending ->
        // GET /automation/status exposes approvals.pending -> POST /automation/approvals resolves it.
        let (st, mut cfg) =
            send_test_req(mgr.clone(), Method::GET, "/automation/config", None).await;
        assert_eq!(st, StatusCode::OK);
        cfg["computer_use"]["require_app_approval"] = json!(true);
        let (st, _) =
            send_test_req(mgr.clone(), Method::PUT, "/automation/config", Some(cfg)).await;
        assert_eq!(st, StatusCode::OK);

        let (st, denied_pending) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/computer",
            Some(json!({ "command": "activate", "args": { "app": "TextEdit" } })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert!(denied_pending["error"]
            .as_str()
            .unwrap_or_default()
            .contains("per-app approval"));

        let (st, status_pending) =
            send_test_req(mgr.clone(), Method::GET, "/automation/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(status_pending["approvals"]["pending"], json!(["textedit"]));

        let (st, approved) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/approvals",
            Some(json!({ "app": "TextEdit", "decision": "session" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(approved["success"], true);

        let (st, status_after) = send_test_req(mgr, Method::GET, "/automation/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(status_after["approvals"]["pending"], json!([]));
        assert!(status_after["approvals"]["session"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "textedit"));
    }

    #[tokio::test]
    async fn automation_repl_and_helper_endpoints_work_and_enforce_methods() {
        let _env_lock = TEST_ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let _dry_open_guard = ScopedEnvVar::set("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");

        let mgr = Arc::new(AutomationManager::new(
            dir.path().to_path_buf(),
            Some(18893),
        ));

        // GET /automation/repl/docs
        let (st, docs) =
            send_test_req(mgr.clone(), Method::GET, "/automation/repl/docs", None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(docs.is_object());

        // POST /automation/repl with valid JS and with invalid JSON
        let (st, repl_ok) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/repl",
            Some(json!({ "session_id": "admin-test", "code": "1 + 2" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(repl_ok["success"], true);

        let (st, _) = send_raw_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/repl",
            Bytes::from_static(b"{bad-json"),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // GET /automation/helper/status
        let (st, helper_status) =
            send_test_req(mgr.clone(), Method::GET, "/automation/helper/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(helper_status.is_object());

        // POST /automation/helper/install rejects malformed JSON before running helper install.
        let (st_bad_install, _) = send_raw_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/helper/install",
            Bytes::from_static(b"{bad-json"),
        )
        .await;
        assert_eq!(st_bad_install, StatusCode::BAD_REQUEST);

        // POST /automation/helper/install & /helper/launch (macOS dry-run returns 200; non-macOS returns 501)
        let (st_install, install_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/helper/install",
            Some(json!({})),
        )
        .await;
        #[cfg(target_os = "macos")]
        {
            assert_eq!(st_install, StatusCode::OK);
            assert_eq!(install_body["success"], true);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = install_body;
            assert!(matches!(
                st_install,
                StatusCode::OK | StatusCode::NOT_IMPLEMENTED
            ));
        }

        let (st_launch, launch_body) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/helper/launch",
            Some(json!({})),
        )
        .await;
        #[cfg(target_os = "macos")]
        {
            assert_eq!(st_launch, StatusCode::OK);
            assert_eq!(launch_body["success"], true);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = launch_body;
            assert!(matches!(
                st_launch,
                StatusCode::OK | StatusCode::NOT_IMPLEMENTED | StatusCode::NOT_FOUND
            ));
        }

        // 405 Method Not Allowed on all 5 new subpaths
        for (method, path) in [
            (Method::GET, "/automation/repl"),
            (Method::POST, "/automation/repl/docs"),
            (Method::POST, "/automation/helper/status"),
            (Method::GET, "/automation/helper/install"),
            (Method::GET, "/automation/helper/launch"),
        ] {
            let (st, _) = send_test_req(mgr.clone(), method, path, None).await;
            assert_eq!(
                st,
                StatusCode::METHOD_NOT_ALLOWED,
                "expected 405 for {path}"
            );
        }
    }

    #[tokio::test]
    async fn automation_agents_endpoints_probe_register_uninstall_and_validate_errors() {
        let _env_lock = TEST_ENV_LOCK.lock().await;
        let dir = tempdir().unwrap();
        let fake_home = tempdir().unwrap();
        std::fs::create_dir_all(fake_home.path().join(".codex")).unwrap();
        std::fs::write(
            fake_home.path().join(".codex/config.toml"),
            "# keep comment\nmodel = \"gpt-5\"\n",
        )
        .unwrap();
        std::fs::write(fake_home.path().join(".claude.json"), r#"{"keep":true}"#).unwrap();

        let _home_guard = ScopedEnvVar::set(
            bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV,
            fake_home.path().as_os_str(),
        );

        let mgr = Arc::new(AutomationManager::new(
            dir.path().to_path_buf(),
            Some(18894),
        ));

        // GET /automation/agents detects seeded agents.
        let (st, agents_resp) =
            send_test_req(mgr.clone(), Method::GET, "/automation/agents", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(agents_resp["detected_count"], 2);
        assert_eq!(agents_resp["registered_count"], 0);

        // POST /automation/agents/register with empty body registers all detected agents.
        let (st, reg_resp) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/agents/register",
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(reg_resp["success"], true);
        assert_eq!(reg_resp["data"]["results"].as_array().unwrap().len(), 2);

        let (st, after_reg) =
            send_test_req(mgr.clone(), Method::GET, "/automation/agents", None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(after_reg["registered_count"], 2);

        // GET /automation/status also carries local_agents.
        let (st, status_resp) =
            send_test_req(mgr.clone(), Method::GET, "/automation/status", None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(status_resp["local_agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == "codex" && a["registered"] == true));

        // POST /automation/agents/uninstall removes entries cleanly.
        let (st, unreg_resp) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/agents/uninstall",
            Some(json!({ "agents": ["codex"] })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(unreg_resp["success"], true);
        assert_eq!(unreg_resp["data"]["results"][0]["action"], "uninstalled");

        // Invalid selector, invalid mode, invalid JSON, and 405 Method Not Allowed.
        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/agents/register",
            Some(json!({ "agents": ["unknown-agent"] })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/agents/register",
            Some(json!({ "mode": "bad-mode" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _) = send_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/agents/uninstall",
            Some(json!({ "agents": ["unknown-agent"] })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _) = send_raw_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/agents/register",
            Bytes::from_static(b"{invalid"),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, _) = send_raw_test_req(
            mgr.clone(),
            Method::POST,
            "/automation/agents/uninstall",
            Bytes::from_static(b"{invalid"),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        for (method, path) in [
            (Method::POST, "/automation/agents"),
            (Method::GET, "/automation/agents/register"),
            (Method::GET, "/automation/agents/uninstall"),
        ] {
            let (st, _) = send_test_req(mgr.clone(), method, path, None).await;
            assert_eq!(st, StatusCode::METHOD_NOT_ALLOWED);
        }
    }
}
