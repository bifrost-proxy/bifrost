//! Self-healing recovery for `Bifrost Computer Use.app` when the helper crashes or
//! is terminated with `kill -9`.
//!
//! Recovery only relaunches the already-installed, already-authorized helper bundle
//! without reinstalling or re-signing it, so macOS TCC permissions remain intact.
use std::io::ErrorKind;
use std::path::Path;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tracing::warn;

use super::helper_protocol::{
    find_installed_cua_helper_app, launch_cua_helper_app_at, remove_cua_helper_endpoint,
    rpc_deadline, CuaHelperClient,
};
use crate::config::{AutomationConfig, AutomationError, Result};

static HELPER_RECOVERY_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn is_readonly_helper_op(op: &str) -> bool {
    matches!(
        op,
        "status" | "apps" | "windows" | "state" | "screenshot" | "clipboard_get"
    )
}

pub(crate) fn is_pre_send_connect_error(err: &AutomationError) -> bool {
    match err {
        AutomationError::Io(io_err) => io_err.kind() == ErrorKind::ConnectionRefused,
        AutomationError::ComputerUse(msg) => msg.contains("failed to connect to CUA helper"),
        _ => false,
    }
}

pub(crate) fn is_helper_transport_error(err: &AutomationError) -> bool {
    if is_pre_send_connect_error(err) {
        return true;
    }
    match err {
        AutomationError::Io(io_err) => matches!(
            io_err.kind(),
            ErrorKind::BrokenPipe
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::UnexpectedEof
                | ErrorKind::NotConnected
        ),
        AutomationError::ComputerUse(msg) => {
            msg.contains("CUA helper closed connection before replying")
        }
        _ => false,
    }
}

fn not_running_error() -> AutomationError {
    AutomationError::PermissionDenied(
        "Bifrost Computer Use.app is not running. Run `bifrost remote setup --launch-helper --open`."
            .into(),
    )
}

/// Relaunches the existing authorized Helper bundle without touching or re-signing it.
pub(super) fn recover_cua_helper_without_resign(data_dir: &Path) -> Result<()> {
    let _guard = HELPER_RECOVERY_LOCK.lock();
    if CuaHelperClient::connect(data_dir).is_some() {
        return Ok(());
    }
    let Some(app_path) = find_installed_cua_helper_app(data_dir) else {
        return Err(not_running_error());
    };
    remove_cua_helper_endpoint(data_dir);
    let status = launch_cua_helper_app_at(data_dir, app_path)?;
    if status.running && CuaHelperClient::connect(data_dir).is_some() {
        return Ok(());
    }
    Err(not_running_error())
}

fn invoke_once(
    client: &CuaHelperClient,
    op: &str,
    args: &Value,
    config: &AutomationConfig,
    host: &super::ComputerService,
) -> Result<Value> {
    host.retain_helper();
    let params = json!({
        "op": op,
        "args": args,
        "config": config,
        "approvals": host.approvals.snapshot(),
        "live_approval": true,
    });
    let timeout = rpc_deadline("cua.execute", &params);
    let cfg = &config.computer_use;
    let wait_ms = super::ComputerService::approval_wait_ms(args, cfg);
    client.call_inner_with_approval(
        "cua.execute",
        params,
        timeout,
        Some(&|app, bundle| {
            host.abort_switch.check()?;
            host.enforce_app_and_approval(cfg, app, bundle, wait_ms)
        }),
    )
}

pub(super) fn execute_on_helper_with_recovery(
    data_dir: &Path,
    op: &str,
    args: &Value,
    config: &AutomationConfig,
    host: &super::ComputerService,
    mut recover: impl FnMut(&Path) -> Result<()>,
) -> Result<Value> {
    let mut recovered_before_call = false;
    let client = match CuaHelperClient::connect(data_dir) {
        Some(client) => client,
        None => {
            warn!(op = %op, "CUA helper unreachable before RPC; attempting auto-recovery");
            recover(data_dir)?;
            recovered_before_call = true;
            CuaHelperClient::connect(data_dir).ok_or_else(not_running_error)?
        }
    };

    match invoke_once(&client, op, args, config, host) {
        Ok(val) => Ok(val),
        Err(err) if !recovered_before_call && is_helper_transport_error(&err) => {
            let pre_send = is_pre_send_connect_error(&err);
            warn!(
                op = %op,
                pre_send,
                error = %err,
                "CUA helper disconnected during RPC; attempting auto-recovery"
            );
            if let Err(recovery_err) = recover(data_dir) {
                return Err(AutomationError::coded(
                    "HELPER_RECOVERY_FAILED",
                    "computer_use",
                    format!(
                        "Bifrost Computer Use.app disconnected during '{op}' ({err}) and automatic restart failed: {recovery_err}"
                    ),
                    "Run `bifrost remote setup --launch-helper --open` and retry.",
                    true,
                    Some(json!({
                        "op": op,
                        "helper_restarted": false,
                        "pre_send": pre_send,
                    })),
                ));
            }
            if pre_send || is_readonly_helper_op(op) {
                let fresh = CuaHelperClient::connect(data_dir).ok_or_else(not_running_error)?;
                return invoke_once(&fresh, op, args, config, host);
            }
            Err(AutomationError::coded(
                "HELPER_RECOVERED",
                "computer_use",
                format!(
                    "Bifrost Computer Use.app crashed during '{op}' and was automatically restarted; verify desktop state before retrying"
                ),
                "Call `computer state` or `computer screenshot` to confirm whether the action took effect, then retry if needed.",
                true,
                Some(json!({
                    "op": op,
                    "helper_restarted": true,
                    "replayed": false,
                })),
            ))
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::helper_protocol::{
        write_cua_helper_endpoint, CuaHelperEndpoint, HelperRpcRequest, HelperRpcResponse,
        CUA_HELPER_BUNDLE_ID, CUA_HELPER_PROTOCOL_VERSION,
    };
    use crate::permissions::PermissionState;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn write_endpoint(dir: &Path, port: u16, token: &str) {
        write_cua_helper_endpoint(
            dir,
            &CuaHelperEndpoint {
                port,
                token: token.to_string(),
                pid: std::process::id(),
                bundle_id: CUA_HELPER_BUNDLE_ID.to_string(),
                protocol_version: CUA_HELPER_PROTOCOL_VERSION,
                accessibility_trusted: true,
                screen_recording_granted: true,
                automation_permission: PermissionState::Granted,
            },
        )
        .unwrap();
    }

    fn spawn_ok_server(expected_op: &'static str) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            // Accept optional connect() probe first, then actual RPC connection.
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: HelperRpcRequest = serde_json::from_str(line.trim()).unwrap();
                assert_eq!(req.params["op"], expected_op);
                let resp = HelperRpcResponse::ok(json!({ "recovered": true, "op": expected_op }));
                writeln!(stream, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
                break;
            }
        });
        (port, handle)
    }

    #[test]
    fn classifies_readonly_ops_and_transport_errors_accurately() {
        for op in [
            "status",
            "apps",
            "windows",
            "state",
            "screenshot",
            "clipboard_get",
        ] {
            assert!(is_readonly_helper_op(op));
        }
        for op in [
            "click",
            "type_text",
            "press_key",
            "paste",
            "drag",
            "window_manage",
        ] {
            assert!(!is_readonly_helper_op(op));
        }

        let refused =
            AutomationError::Io(std::io::Error::new(ErrorKind::ConnectionRefused, "refused"));
        assert!(is_pre_send_connect_error(&refused));
        assert!(is_helper_transport_error(&refused));

        let broken = AutomationError::Io(std::io::Error::new(ErrorKind::BrokenPipe, "broken"));
        assert!(!is_pre_send_connect_error(&broken));
        assert!(is_helper_transport_error(&broken));

        let eof =
            AutomationError::ComputerUse("CUA helper closed connection before replying".into());
        assert!(!is_pre_send_connect_error(&eof));
        assert!(is_helper_transport_error(&eof));

        let timeout = AutomationError::Io(std::io::Error::new(ErrorKind::TimedOut, "timeout"));
        assert!(!is_helper_transport_error(&timeout));
        assert!(!is_helper_transport_error(&AutomationError::PolicyDenied(
            "blocked".into()
        )));
    }

    #[test]
    fn stale_dead_endpoint_recovers_and_executes_once() {
        let dir = tempfile::tempdir().unwrap();
        // Bind and immediately drop a listener so the port refuses connections (simulates kill -9).
        let dead_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        write_endpoint(dir.path(), dead_port, "tok");

        let host = crate::computer::ComputerService::with_default_backend(
            crate::policy::AbortSwitch::new(),
        );
        let recoveries = Arc::new(AtomicUsize::new(0));
        let recoveries_cb = recoveries.clone();
        let mut server_handle = None;

        let res = execute_on_helper_with_recovery(
            dir.path(),
            "state",
            &json!({}),
            &AutomationConfig::default(),
            &host,
            |d| {
                recoveries_cb.fetch_add(1, Ordering::SeqCst);
                let (port, handle) = spawn_ok_server("state");
                server_handle = Some(handle);
                write_endpoint(d, port, "tok");
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(recoveries.load(Ordering::SeqCst), 1);
        assert_eq!(res["recovered"], true);
        assert_eq!(res["op"], "state");
        server_handle.unwrap().join().unwrap();
    }

    #[test]
    fn mid_flight_kill9_retries_readonly_but_never_replays_mutating_ops() {
        // 1. Read-only op ("state") dies with EOF mid-flight -> recovers and retries once -> Ok.
        {
            let dir = tempfile::tempdir().unwrap();
            let crash_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let crash_port = crash_listener.local_addr().unwrap().port();
            let crash_thread = std::thread::spawn(move || {
                let _probe = crash_listener.accept().ok();
                if let Ok((stream, _)) = crash_listener.accept() {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                    // Drop immediately to simulate kill -9 EOF.
                }
            });
            write_endpoint(dir.path(), crash_port, "tok");

            let host = crate::computer::ComputerService::with_default_backend(
                crate::policy::AbortSwitch::new(),
            );
            let mut recovered_handle = None;
            let res = execute_on_helper_with_recovery(
                dir.path(),
                "state",
                &json!({}),
                &AutomationConfig::default(),
                &host,
                |d| {
                    let (port, handle) = spawn_ok_server("state");
                    recovered_handle = Some(handle);
                    write_endpoint(d, port, "tok");
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(res["recovered"], true);
            crash_thread.join().unwrap();
            recovered_handle.unwrap().join().unwrap();
        }

        // 2. Mutating op ("click") dies with EOF mid-flight -> recovers helper, does NOT replay click,
        //    and returns structured retryable HELPER_RECOVERED error.
        {
            let dir = tempfile::tempdir().unwrap();
            let crash_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let crash_port = crash_listener.local_addr().unwrap().port();
            let crash_thread = std::thread::spawn(move || {
                let _probe = crash_listener.accept().ok();
                if let Ok((stream, _)) = crash_listener.accept() {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                }
            });
            write_endpoint(dir.path(), crash_port, "tok");

            let host = crate::computer::ComputerService::with_default_backend(
                crate::policy::AbortSwitch::new(),
            );
            let recoveries = Arc::new(AtomicUsize::new(0));
            let recoveries_cb = recoveries.clone();
            let err = execute_on_helper_with_recovery(
                dir.path(),
                "click",
                &json!({"x": 10, "y": 20}),
                &AutomationConfig::default(),
                &host,
                |_| {
                    recoveries_cb.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .unwrap_err();
            assert_eq!(recoveries.load(Ordering::SeqCst), 1);
            assert_eq!(err.error_code(), "HELPER_RECOVERED");
            assert!(err.to_structured().retryable);
            crash_thread.join().unwrap();
        }

        // 3. Mid-flight crash where recovery itself fails returns HELPER_RECOVERY_FAILED.
        {
            let dir = tempfile::tempdir().unwrap();
            let crash_listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let crash_port = crash_listener.local_addr().unwrap().port();
            let crash_thread = std::thread::spawn(move || {
                let _probe = crash_listener.accept().ok();
                if let Ok((stream, _)) = crash_listener.accept() {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    let _ = reader.read_line(&mut line);
                }
            });
            write_endpoint(dir.path(), crash_port, "tok");

            let host = crate::computer::ComputerService::with_default_backend(
                crate::policy::AbortSwitch::new(),
            );
            let err = execute_on_helper_with_recovery(
                dir.path(),
                "state",
                &json!({}),
                &AutomationConfig::default(),
                &host,
                |_| Err(AutomationError::ComputerUse("launch failed".into())),
            )
            .unwrap_err();
            assert_eq!(err.error_code(), "HELPER_RECOVERY_FAILED");
            crash_thread.join().unwrap();
        }
    }

    #[test]
    fn non_transport_errors_skip_recovery_and_already_live_helper_short_circuits() {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            // 1st accept: recover_cua_helper_without_resign connect probe
            let _ = listener.accept().ok();
            // 2nd accept: execute_on_helper connect probe
            let _ = listener.accept().ok();
            // 3rd accept: RPC call returning policy_denied
            if let Ok((mut stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) > 0 {
                    let resp = HelperRpcResponse::err("policy_denied:blocked app");
                    let _ = writeln!(stream, "{}", serde_json::to_string(&resp).unwrap());
                }
            }
        });
        write_endpoint(dir.path(), port, "tok");

        // Already live helper short-circuits recovery without relaunching.
        recover_cua_helper_without_resign(dir.path()).unwrap();

        let host = crate::computer::ComputerService::with_default_backend(
            crate::policy::AbortSwitch::new(),
        );
        let recoveries = Arc::new(AtomicUsize::new(0));
        let recoveries_cb = recoveries.clone();
        let err = execute_on_helper_with_recovery(
            dir.path(),
            "click",
            &json!({"x": 1, "y": 2}),
            &AutomationConfig::default(),
            &host,
            |_| {
                recoveries_cb.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(matches!(err, AutomationError::PolicyDenied(_)));
        assert_eq!(recoveries.load(Ordering::SeqCst), 0);
        handle.join().unwrap();
    }
}
