use super::*;

fn extract_xy(params: &Value) -> Option<(f64, f64)> {
    let x = params.get("x").and_then(Value::as_f64)?;
    let y = params.get("y").and_then(Value::as_f64)?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

// Only an explicit authorization request from the freshly installed Helper
// can retire a stale ad-hoc identity. Never reset Automation or another service.
pub(super) fn reset_missing_permission(
    id: &str,
    granted: bool,
    dry_run: bool,
    tool: &Path,
) -> Result<()> {
    if dry_run || granted {
        return Ok(());
    }
    let service = match id {
        "accessibility" => "Accessibility",
        "screen_recording" => "ScreenCapture",
        _ => return Ok(()),
    };
    let result = std::process::Command::new(tool)
        .args(["reset", service, CUA_HELPER_BUNDLE_ID])
        .output()?;
    if !result.status.success() {
        return Err(AutomationError::ComputerUse(format!(
            "Could not reset {service} for Bifrost Computer Use.app. Remove its old entry in System Settings and retry. {}",
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(())
}

pub(super) fn handle_helper_rpc_request(
    req: HelperRpcRequest,
    expected_token: &str,
    state: &Arc<Mutex<HelperRuntimeState>>,
    computer: &Arc<ComputerService>,
    abort: &AbortSwitch,
    data_dir: &Path,
    stream: Option<&std::net::TcpStream>,
) -> HelperRpcResponse {
    if req.token != expected_token {
        return HelperRpcResponse::err("unauthorized: invalid CUA helper token");
    }

    match req.method.as_str() {
        "ping" => {
            let (visible, window_id) = {
                let s = state.lock();
                (
                    s.visible,
                    s.target.as_ref().filter(|_| s.visible).map(|b| b.id),
                )
            };
            HelperRpcResponse::ok(json!({
                "bundle_id": CUA_HELPER_BUNDLE_ID,
                "pid": std::process::id(),
                "accessibility_trusted": macos_is_accessibility_trusted(),
                "screen_recording_granted": macos_has_screen_recording_permission(),
                "automation_permission": macos_probe_automation_permission(false),
                "overlay_visible": visible,
                "overlay_window_id": window_id,
                "aborted": abort.is_aborted(),
            }))
        }
        "permissions.request" | "permissions.open" => {
            let Some(permission_id) = req
                .params
                .get("permission_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return HelperRpcResponse::err(format!(
                    "invalid_argument: {} requires 'permission_id'",
                    req.method
                ));
            };
            let result = if req.method == "permissions.request" {
                request_system_permission_consent(permission_id).map(|()| None)
            } else {
                let granted = match permission_id {
                    "accessibility" => macos_is_accessibility_trusted(),
                    "screen_recording" => macos_has_screen_recording_permission(),
                    _ => false,
                };
                let dry = std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1");
                if let Err(e) = reset_missing_permission(
                    permission_id,
                    granted,
                    dry,
                    Path::new("/usr/bin/tccutil"),
                ) {
                    return HelperRpcResponse::err(encode_helper_error(&e));
                }
                // A process which preflighted a denial before tccutil reset can
                // retain the old TCC decision. Request on a new process once.
                if !dry
                    && !granted
                    && matches!(permission_id, "accessibility" | "screen_recording")
                    && req.params.get("fresh_process").and_then(Value::as_bool) == Some(true)
                {
                    return HelperRpcResponse::ok(json!({"restart_for_consent":true}));
                }
                // Opening Settings here can cover the native confirmation dialog.
                request_system_permission_consent(permission_id).and_then(|()| {
                    require_permission_settings_url(permission_id).map(|url| Some(url.to_owned()))
                })
            };
            match result {
                Ok(opened_url) => {
                    let mut payload = json!({
                        "permission_id": permission_id,
                        "accessibility_trusted": macos_is_accessibility_trusted(),
                        "screen_recording_granted": macos_has_screen_recording_permission(),
                        "automation_permission": macos_probe_automation_permission(false),
                    });
                    if let Some(url) = opened_url {
                        payload["opened_url"] = json!(url);
                    }
                    HelperRpcResponse::ok(payload)
                }
                Err(err) => HelperRpcResponse::err(encode_helper_error(&err)),
            }
        }
        "overlay.show" => {
            abort.mark_takeover_active(15_000);
            state.lock().visible = true;
            HelperRpcResponse::ok(json!({ "visible": true }))
        }
        "overlay.hide" => {
            let mut guard = state.lock();
            guard.visible = false;
            guard.dragging = false;
            guard.ripple = None;
            HelperRpcResponse::ok(json!({ "visible": false }))
        }
        "overlay.cursor_move" => {
            if let Some((x, y)) = extract_xy(&req.params) {
                abort.mark_takeover_active(15_000);
                let mut guard = state.lock();
                guard.visible = true;
                guard.dragging = false;
                guard.cursor_target = Some((x, y));
                if guard.cursor_current.is_none() {
                    guard.cursor_current = Some((x, y));
                }
                HelperRpcResponse::ok(json!({ "x": x, "y": y }))
            } else {
                HelperRpcResponse::err(
                    "invalid_argument: overlay.cursor_move requires numeric x, y",
                )
            }
        }
        "overlay.cursor_click" => {
            if let Some((x, y)) = extract_xy(&req.params) {
                let button = req
                    .params
                    .get("button")
                    .and_then(Value::as_str)
                    .unwrap_or("left")
                    .to_string();
                abort.mark_takeover_active(15_000);
                let mut guard = state.lock();
                guard.visible = true;
                guard.dragging = false;
                guard.cursor_target = Some((x, y));
                if guard.cursor_current.is_none() {
                    guard.cursor_current = Some((x, y));
                }
                guard.ripple = Some(ClickRipple {
                    x,
                    y,
                    button,
                    started_at: Instant::now(),
                });
                HelperRpcResponse::ok(json!({ "x": x, "y": y }))
            } else {
                HelperRpcResponse::err(
                    "invalid_argument: overlay.cursor_click requires numeric x, y",
                )
            }
        }
        "overlay.cursor_drag" => {
            if let Some((x, y)) = extract_xy(&req.params) {
                abort.mark_takeover_active(15_000);
                let mut guard = state.lock();
                guard.visible = true;
                guard.dragging = true;
                guard.cursor_target = Some((x, y));
                if guard.cursor_current.is_none() {
                    guard.cursor_current = Some((x, y));
                }
                HelperRpcResponse::ok(json!({ "x": x, "y": y }))
            } else {
                HelperRpcResponse::err(
                    "invalid_argument: overlay.cursor_drag requires numeric x, y",
                )
            }
        }
        "cua.execute" => {
            let Some(op) = req.params.get("op").and_then(Value::as_str) else {
                return HelperRpcResponse::err("invalid_argument: cua.execute requires 'op'");
            };
            let mut args = req.params.get("args").cloned().unwrap_or_else(|| json!({}));
            let cfg: AutomationConfig = req
                .params
                .get("config")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_else(|| AutomationConfig::load(data_dir).unwrap_or_default());

            let windows = if matches!(op, "status" | "abort" | "apps" | "windows") {
                Vec::new()
            } else {
                computer.backend.list_windows().unwrap_or_default()
            };
            let target = window_target::resolve(&args, &windows);
            // Resolve a window selector to its actual owner before policy checks
            // and foreground fallback. Never send a stale selector to the desktop.
            if let Some(w) = target {
                if !matches!(op, "state" | "screenshot" | "window_manage")
                    && crate::computer::opt_str(&args, "app").is_none()
                {
                    args["app"] = json!(w.bundle_id.as_ref().unwrap_or(&w.app));
                }
            } else if (crate::computer::opt_u64(&args, "window_id").is_some()
                || crate::computer::opt_u64(&args, "pid").is_some())
                && crate::policy::computer_action_tier(op) == crate::policy::ActionTier::Control
                && op != "window_manage"
            {
                return HelperRpcResponse::err(
                    "not_found: requested target window is no longer visible",
                );
            }
            let destination = window_target::route(op, &args, target);
            let moving = matches!(op, "mouse_move" | "hover");
            if (moving || op == "scroll") && destination.is_some() {
                // The resolver also supplies the exact window for app-only requests.
                args["window_id"] = json!(target.map(|w| w.id));
                computer.cursors.lock().retain(|&(pid, id), _| {
                    windows.iter().any(|w| w.pid as i32 == pid && w.id == id)
                });
            }
            if !matches!(op, "status" | "abort" | "apps" | "windows") {
                abort.mark_takeover_active(15_000);
                let mut guard = state.lock();
                guard.visible = true;
                let frame = target.map(window_target::frame);
                if guard.target != frame {
                    guard.cursor_target = None;
                    guard.cursor_current = None;
                    guard.ripple = None;
                    guard.target = frame;
                }
                if let Some((x, y)) = extract_xy(&args).filter(|_| !moving) {
                    guard.cursor_target = Some((x, y));
                    if guard.cursor_current.is_none() {
                        guard.cursor_current = Some((x, y));
                    }
                    if op == "click" {
                        let btn = args
                            .get("button")
                            .and_then(Value::as_str)
                            .unwrap_or("left")
                            .to_string();
                        guard.ripple = Some(ClickRipple {
                            x,
                            y,
                            button: btn,
                            started_at: Instant::now(),
                        });
                    }
                }
            }

            let mut scoped;
            let computer = if let Some(snapshot) = req.params.get("approvals") {
                let Ok(decisions) = serde_json::from_value(snapshot.clone()) else {
                    return HelperRpcResponse::err("invalid_argument: invalid app approvals");
                };
                scoped = computer.for_request(decisions);
                if req.params["live_approval"] == true {
                    scoped.approval_stream = stream.and_then(|s| s.try_clone().ok());
                    if scoped.approval_stream.is_none() {
                        return HelperRpcResponse::err(
                            "policy_denied:approval channel unavailable",
                        );
                    }
                }
                &scoped
            } else {
                computer.as_ref()
            };
            match window_target::with_destination(destination, || {
                computer.execute_command(op, &args, AutomationScope::Control, &cfg)
            }) {
                Ok(val) => {
                    if let Some(point) = val
                        .get("moved")
                        .or_else(|| val.get("scrolled"))
                        .and_then(extract_xy)
                    {
                        let mut guard = state.lock();
                        if guard.target == target.map(window_target::frame) {
                            guard.cursor_target = Some(point);
                            guard.cursor_current.get_or_insert(point);
                        }
                    }
                    HelperRpcResponse::ok(val)
                }
                Err(err) => HelperRpcResponse::err(encode_helper_error(&err)),
            }
        }
        "inputs.release" => {
            computer.on_abort();
            state.lock().dragging = false;
            HelperRpcResponse::ok(json!({"released":true}))
        }
        "abort.poll" => HelperRpcResponse::ok(json!({
            "aborted": abort.is_aborted(),
            "status": abort.status(),
        })),
        "abort.reset" => {
            computer.reset_abort();
            HelperRpcResponse::ok(json!({
                "aborted": false,
                "status": abort.status(),
            }))
        }
        "shutdown" => {
            state.lock().shutdown_requested = true;
            HelperRpcResponse::ok(json!({ "stopping": true }))
        }
        other => HelperRpcResponse::err(format!("invalid_argument: unknown method '{other}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::coverage_tests::CovMockBackend;

    #[test]
    fn background_moves_accumulate_per_window_across_helper_requests() {
        let dir = tempfile::tempdir().unwrap();
        let abort = AbortSwitch::new();
        let backend = Arc::new(CovMockBackend::new());
        let mut other = backend.windows.read()[0].clone();
        other.id = 11;
        backend.windows.write().push(other);
        let computer = Arc::new(ComputerService::new(backend.clone(), abort.clone()));
        let state = Arc::new(Mutex::new(HelperRuntimeState::new()));
        let mut cfg = AutomationConfig::default();
        cfg.computer_use.settle_ms = 0;
        let send = |op: &str, args: Value, expected: (f64, f64)| {
            // Simulate independent physical mouse activity between every RPC.
            *backend.cursor.write() = (80.0, 50.0);
            let response = handle_helper_rpc_request(
                HelperRpcRequest {
                    token: "test".into(),
                    method: "cua.execute".into(),
                    params: json!({"op": op, "args": args, "config": cfg,
                        "approvals": computer.approvals.snapshot()}),
                },
                "test",
                &state,
                &computer,
                &abort,
                dir.path(),
                None,
            );
            assert!(response.ok, "{:?}", response.error);
            let result = response.result.unwrap();
            let key = if op == "scroll" { "scrolled" } else { "moved" };
            assert_eq!(extract_xy(&result[key]), Some(expected));
            assert_eq!(state.lock().cursor_target, Some(expected));
        };
        send(
            "mouse_move",
            json!({"app":"Notes","x":30,"y":40}),
            (30., 40.),
        );
        let delta = json!({"app":"Notes","relative":true,"dx":4,"dy":-1});
        send("hover", delta.clone(), (34., 39.));
        send(
            "mouse_move",
            json!({"app":"Safari","relative":true,"dx":9}),
            (89., 50.),
        );
        send(
            "hover",
            json!({"window_id":11,"relative":true,"dy":5}),
            (80., 55.),
        );
        send("mouse_move", delta.clone(), (38., 38.));
        backend.windows.write().retain(|w| w.id != 11);
        send("hover", delta.clone(), (42., 37.));
        assert!(!computer.cursors.lock().contains_key(&(100, 11)));
        send("scroll", json!({"app":"Notes"}), (42., 37.));
        send("scroll", json!({"app":"Safari"}), (89., 50.));
        send(
            "scroll",
            json!({"app":"Notes","x":100,"y":200}),
            (100., 200.),
        );
        assert!(backend
            .calls
            .lock()
            .iter()
            .any(|s| s.starts_with("scroll_u:Some(42.0),Some(37.0)")));
        send("scroll", json!({"app":"Notes"}), (100., 200.));
        computer.on_abort();
        send("hover", delta, (84., 49.));
    }
}

#[cfg(test)]
mod approval_tests {
    use super::*;
    use crate::computer::coverage_tests::CovMockBackend;
    use crate::computer::helper_protocol::{
        execute_on_helper, write_cua_helper_endpoint, CuaHelperEndpoint,
    };
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn point_approval_round_trip_waits_on_host_and_never_replays_input() {
        for decision in [None, Some(false), Some(true)] {
            let dir = tempfile::tempdir().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            write_cua_helper_endpoint(
                dir.path(),
                &CuaHelperEndpoint {
                    port: listener.local_addr().unwrap().port(),
                    token: "test".into(),
                    pid: std::process::id(),
                    bundle_id: CUA_HELPER_BUNDLE_ID.into(),
                    accessibility_trusted: true,
                    screen_recording_granted: true,
                    automation_permission: crate::permissions::PermissionState::Unknown,
                },
            )
            .unwrap();
            let backend = Arc::new(CovMockBackend::new());
            let host = ComputerService::new(backend.clone(), AbortSwitch::new());
            host.approvals.approve("Notes");
            let mut cfg = AutomationConfig::default();
            cfg.computer_use.settle_ms = 0;
            cfg.computer_use.max_actions_per_minute = 1;
            cfg.computer_use.require_app_approval = true;
            let args =
                json!({"x":640,"y":45,"wait_for_approval_ms":if decision.is_some(){3000}else{0}});
            std::thread::scope(|scope| {
                let client =
                    scope.spawn(|| execute_on_helper(dir.path(), "click", &args, &cfg, &host));
                let ui = scope.spawn(|| {
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
                    while !host
                        .approvals
                        .snapshot()
                        .pending
                        .iter()
                        .any(|id| id == "com.apple.safari")
                    {
                        assert!(
                            std::time::Instant::now() < until,
                            "host never received pending Safari request"
                        );
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    if let Some(allow) = decision {
                        if allow {
                            host.approvals.approve("Safari");
                        } else {
                            host.approvals.deny("com.apple.safari");
                        }
                    }
                });
                drop(listener.accept().unwrap()); // client probe
                let (mut socket, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&socket).read_line(&mut line).unwrap();
                let abort = AbortSwitch::new();
                let response = handle_helper_rpc_request(
                    serde_json::from_str(&line).unwrap(),
                    "test",
                    &Arc::new(Mutex::new(HelperRuntimeState::new())),
                    &Arc::new(ComputerService::new(backend.clone(), abort.clone())),
                    &abort,
                    dir.path(),
                    Some(&socket),
                );
                let _ = writeln!(socket, "{}", serde_json::to_string(&response).unwrap());
                ui.join().unwrap();
                let result = client.join().unwrap();
                if decision == Some(true) {
                    assert!(result.is_ok(), "{result:?}");
                } else {
                    assert!(
                        matches!(result, Err(AutomationError::PolicyDenied(_))),
                        "{result:?}"
                    );
                }
                assert_eq!(
                    backend
                        .calls
                        .lock()
                        .iter()
                        .filter(|s| s.starts_with("click_opt:"))
                        .count(),
                    usize::from(decision == Some(true))
                );
            });
        }
    }
}
