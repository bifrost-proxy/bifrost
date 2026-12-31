use std::collections::HashSet;

use super::*;
use crate::computer::helper_protocol::HelperCaptureRequest;
use crate::computer::macos_capture::{
    capture_screenshot_with_context, is_window_blocked, list_on_screen_windows_checked,
    merge_blocked_apps, resolve_app_primary_window,
};
use crate::config::ComputerUseConfig;

pub(super) fn extract_xy(params: &Value) -> Option<(f64, f64)> {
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

fn execute_helper_capture_request(
    req: &HelperCaptureRequest,
    data_dir: &Path,
) -> Result<crate::computer::ScreenshotOutput> {
    if !macos_has_screen_recording_permission() {
        return Err(AutomationError::PermissionDenied(
            "macOS Screen Recording permission is required for Bifrost Computer Use.app"
                .to_string(),
        ));
    }

    let cfg = AutomationConfig::load(data_dir)
        .map(|c| c.computer_use)
        .unwrap_or_default();
    let default_blocked = ComputerUseConfig::default().blocked_apps;
    let merged_cfg_blocked = merge_blocked_apps(&default_blocked, &cfg.blocked_apps);
    let merged_blocked_apps = merge_blocked_apps(&merged_cfg_blocked, &req.blocked_apps);
    let blocked_policy_cfg = ComputerUseConfig {
        enabled: true,
        allowed_apps: Vec::new(),
        blocked_apps: merged_blocked_apps.clone(),
        block_private_browser_windows: cfg.block_private_browser_windows,
        ..ComputerUseConfig::default()
    };

    let windows = list_on_screen_windows_checked()?;
    let mut blocked_ids_set: HashSet<u64> = req.blocked_window_ids.iter().copied().collect();
    for w in &windows {
        if is_window_blocked(&blocked_policy_cfg, w) {
            blocked_ids_set.insert(w.id);
        }
    }
    let blocked_window_ids: Vec<u64> = blocked_ids_set.iter().copied().collect();

    let app_target = req.app.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let bundle_target = req
        .bundle_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let wid = if let Some(id) = req.window_id {
        Some(id)
    } else if req.display_index.is_none()
        && !req.all_displays
        && (app_target.is_some() || bundle_target.is_some())
    {
        if let Some(win) = resolve_app_primary_window(&windows, app_target, bundle_target) {
            Some(win.id)
        } else if req.strict_app_window {
            let label = app_target.or(bundle_target).unwrap_or("");
            return Err(AutomationError::NotFound(format!(
                "no on-screen window found for app '{label}'"
            )));
        } else {
            None
        }
    } else {
        None
    };

    if let Some(id) = wid {
        if blocked_ids_set.contains(&id) {
            return Err(AutomationError::PolicyDenied(format!(
                "target window {id} belongs to a blocked application"
            )));
        }
    }

    let max_width = req.max_width.unwrap_or(cfg.max_screenshot_width);
    let mut shot = capture_screenshot_with_context(
        wid,
        req.display_index,
        req.all_displays,
        req.format,
        max_width,
        &blocked_window_ids,
        &merged_blocked_apps,
        &windows,
        true,
    )?;
    if shot.window_id.is_none() {
        shot.window_id = wid;
    }
    if shot.app.is_none() {
        shot.app = wid
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .map(|w| w.app.clone());
    }
    Ok(shot)
}

pub(crate) fn handle_helper_rpc_request(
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
            let (visible, window_id, cursor_visible, controls_visible) = {
                let s = state.lock();
                (
                    s.visible,
                    s.target.as_ref().filter(|_| s.visible).map(|b| b.id),
                    s.visible && s.cursor_visible,
                    s.visible && s.controls_visible,
                )
            };
            let sck = macos_sck::probe_sck_capabilities();
            let frontmost_app = computer.backend.frontmost_app().ok().flatten();
            HelperRpcResponse::ok(json!({
                "bundle_id": CUA_HELPER_BUNDLE_ID,
                "version": env!("CARGO_PKG_VERSION"),
                "protocol_version": CUA_HELPER_PROTOCOL_VERSION,
                "pid": std::process::id(),
                "accessibility_trusted": macos_is_accessibility_trusted(),
                "screen_recording_granted": macos_has_screen_recording_permission(),
                "automation_permission": macos_probe_automation_permission(false),
                "frontmost_app": frontmost_app,
                "overlay_visible": visible,
                "overlay_window_id": window_id,
                "overlay_cursor_visible": cursor_visible,
                "overlay_controls_visible": controls_visible,
                "aborted": abort.is_aborted(),
                "screencapturekit_available": sck.available,
                "screencapturekit_screenshot_manager": sck.screenshot_manager_available,
                "screencapturekit_stream": sck.stream_available,
                "capture_rpc_supported": true,
            }))
        }
        "capture.capabilities" => {
            let sck = macos_sck::probe_sck_capabilities();
            HelperRpcResponse::ok(json!({
                "available": sck.available,
                "screenshot_manager_available": sck.screenshot_manager_available,
                "stream_available": sck.stream_available,
                "screen_recording_granted": macos_has_screen_recording_permission(),
                "screen_locked": macos_objc::is_screen_locked(),
            }))
        }
        "capture.screenshot" => {
            if let Err(err) = abort.check() {
                macos_sck::invalidate_warm_stream();
                return HelperRpcResponse::err(encode_helper_error(&err));
            }
            let cap_req: HelperCaptureRequest = match serde_json::from_value(req.params) {
                Ok(v) => v,
                Err(err) => {
                    return HelperRpcResponse::err(format!("invalid_argument: {err}"));
                }
            };
            match execute_helper_capture_request(&cap_req, data_dir) {
                Ok(shot) => match serde_json::to_value(shot) {
                    Ok(v) => HelperRpcResponse::ok(v),
                    Err(err) => HelperRpcResponse::err(format!("json: {err}")),
                },
                Err(err) => HelperRpcResponse::err(encode_helper_error(&err)),
            }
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
            let mut guard = state.lock();
            guard.show();
            HelperRpcResponse::ok(json!({ "visible": true }))
        }
        "overlay.hide" => {
            macos_sck::invalidate_warm_stream();
            macos_objc::disarm_foreground_mouse_takeover_window();
            let mut guard = state.lock();
            guard.hide();
            HelperRpcResponse::ok(json!({ "visible": false }))
        }
        "overlay.cursor_move" => {
            if let Some((x, y)) = extract_xy(&req.params) {
                abort.mark_takeover_active(15_000);
                let mut guard = state.lock();
                guard.show();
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
                guard.show();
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
                guard.show();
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
            macos_objc::sync_mouse_takeover_policy(cfg.computer_use.abort_on_mouse_takeover);

            let has_explicit_target = crate::computer::opt_u64(&args, "window_id").is_some()
                || crate::computer::opt_u64(&args, "pid").is_some()
                || crate::computer::opt_str(&args, "app").is_some()
                || crate::computer::opt_str(&args, "bundle_id").is_some();
            let needs_window_routing =
                !matches!(op, "status" | "abort" | "apps" | "windows" | "batch")
                    && (has_explicit_target || cursor::keyboard_input(op));
            let windows = if !needs_window_routing {
                Vec::new()
            } else if matches!(op, "window_manage" | "state" | "screenshot") {
                computer.backend.list_windows().unwrap_or_default()
            } else {
                computer
                    .backend
                    .list_on_screen_windows()
                    .unwrap_or_default()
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
            // Untargeted keyboard events go to the active app. Use its
            // front window for feedback only, never to change input routing.
            let marker = target.or_else(|| {
                if !cursor::keyboard_input(op)
                    || crate::computer::opt_str(&args, "app").is_some()
                    || crate::computer::opt_str(&args, "bundle_id").is_some()
                {
                    return None;
                }
                let active = computer.backend.frontmost_app().ok()??;
                windows.iter().find(|w| w.pid == active.pid)
            });
            let moving = matches!(op, "mouse_move" | "hover");
            if (moving || op == "scroll") && destination.is_some() {
                // The resolver also supplies the exact window for app-only requests.
                args["window_id"] = json!(target.map(|w| w.id));
                computer.cursors.lock().retain(|&(pid, id), _| {
                    windows.iter().any(|w| w.pid as i32 == pid && w.id == id)
                });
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
            // Only retire feedback started by this request. A delayed failure
            // must not hide a newer request's window, even for the same target.
            let started = if !matches!(op, "status" | "abort" | "apps" | "windows") {
                let mut guard = state.lock();
                let frame = marker.map(window_target::frame);
                let new_marker = !guard.visible || guard.target != frame;
                guard.show();
                guard.track_window(frame);
                abort.mark_takeover_active(15_000);
                new_marker.then_some(guard.revision)
            } else {
                None
            };
            let read_only_window_cache =
                (op == "state" && !windows.is_empty()).then(|| windows.clone());
            match window_target::with_cached_windows(read_only_window_cache, || {
                window_target::with_destination(destination, || {
                    computer.execute_command(op, &args, AutomationScope::Control, &cfg)
                })
            }) {
                Ok(val) => {
                    cursor::after_input(state, computer, marker, op, &args, &val);
                    HelperRpcResponse::ok(val)
                }
                Err(err) => {
                    if let Some(revision) = started {
                        let mut guard = state.lock();
                        if guard.revision == revision
                            && crate::policy::computer_action_tier(op)
                                == crate::policy::ActionTier::Control
                        {
                            guard.hide();
                        }
                    }
                    HelperRpcResponse::err(encode_helper_error(&err))
                }
            }
        }
        "inputs.release" => {
            macos_sck::invalidate_warm_stream();
            computer.on_abort();
            state.lock().dragging = false;
            HelperRpcResponse::ok(json!({"released":true}))
        }
        "abort.poll" => {
            if let Ok(disk_cfg) = AutomationConfig::load(data_dir) {
                macos_objc::sync_mouse_takeover_policy(
                    disk_cfg.computer_use.abort_on_mouse_takeover,
                );
            }
            HelperRpcResponse::ok(json!({
                "aborted": abort.is_aborted(),
                "status": abort.status(),
                "abort_on_mouse_takeover": macos_objc::mouse_takeover_policy_enabled(),
            }))
        }
        "abort.reset" => {
            macos_objc::disarm_foreground_mouse_takeover_window();
            computer.reset_abort();
            HelperRpcResponse::ok(json!({
                "aborted": false,
                "status": abort.status(),
            }))
        }
        "shutdown" => {
            macos_sck::invalidate_warm_stream();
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
        let rejected = handle_helper_rpc_request(
            HelperRpcRequest {
                token: "test".into(),
                method: "cua.execute".into(),
                params: json!({"op":"hover","args":{"app":"Notes"},"config":cfg}),
            },
            "test",
            &state,
            &computer,
            &abort,
            dir.path(),
            None,
        );
        assert!(!rejected.ok);
        assert!(!state.lock().visible);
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
        {
            let mut windows = backend.windows.write();
            windows[0].x += 80.;
            windows[0].y -= 50.;
        }
        send("scroll", json!({"app":"Notes"}), (180., 150.));
        send("hover", delta.clone(), (184., 149.));
        send("scroll", json!({"app":"Safari"}), (89., 50.));
        computer.on_abort();
        send("hover", delta, (84., 49.));
    }

    #[test]
    fn desktop_mutation_lock_serializes_concurrent_control_rpcs_without_blocking_abort_or_status() {
        assert!(crate::computer::requires_desktop_mutation_lock("click"));
        assert!(crate::computer::requires_desktop_mutation_lock("type_text"));
        assert!(crate::computer::requires_desktop_mutation_lock("press_key"));
        assert!(crate::computer::requires_desktop_mutation_lock("scroll"));
        assert!(crate::computer::requires_desktop_mutation_lock("drag"));
        assert!(crate::computer::requires_desktop_mutation_lock("paste"));
        assert!(crate::computer::requires_desktop_mutation_lock(
            "clipboard_set"
        ));
        assert!(crate::computer::requires_desktop_mutation_lock(
            "window_manage"
        ));
        assert!(!crate::computer::requires_desktop_mutation_lock("status"));
        assert!(!crate::computer::requires_desktop_mutation_lock("state"));
        assert!(!crate::computer::requires_desktop_mutation_lock(
            "screenshot"
        ));
        assert!(!crate::computer::requires_desktop_mutation_lock("apps"));
        assert!(!crate::computer::requires_desktop_mutation_lock("windows"));
        assert!(!crate::computer::requires_desktop_mutation_lock("abort"));
        assert!(!crate::computer::requires_desktop_mutation_lock(
            "approve_app"
        ));

        let dir = tempfile::tempdir().unwrap();
        let abort = AbortSwitch::new();
        let backend = Arc::new(CovMockBackend::new());
        let computer = Arc::new(ComputerService::new(backend.clone(), abort.clone()));
        let state = Arc::new(Mutex::new(HelperRuntimeState::new()));
        let mut cfg = AutomationConfig::default();
        cfg.computer_use.settle_ms = 0;

        // Hold desktop_mutation_lock to simulate Worker A mid-action; Worker B's mutating RPC
        // must wait until released, while status/abort must proceed immediately without deadlock.
        let held = computer.desktop_mutation_lock.lock();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let c_b = computer.clone();
        let s_b = state.clone();
        let a_b = abort.clone();
        let d_b = dir.path().to_path_buf();
        let cfg_b = cfg.clone();
        let worker_b = std::thread::spawn(move || {
            let resp = handle_helper_rpc_request(
                HelperRpcRequest {
                    token: "test".into(),
                    method: "cua.execute".into(),
                    params: json!({
                        "op": "type_text",
                        "args": {"text": "worker-b"},
                        "config": cfg_b,
                    }),
                },
                "test",
                &s_b,
                &c_b,
                &a_b,
                &d_b,
                None,
            );
            let _ = done_tx.send(resp);
        });

        // Worker B is blocked on the mutex while Worker A holds it.
        assert!(done_rx.recv_timeout(Duration::from_millis(60)).is_err());

        // Read-only status succeeds immediately even while mutation lock is held.
        let status_resp = handle_helper_rpc_request(
            HelperRpcRequest {
                token: "test".into(),
                method: "cua.execute".into(),
                params: json!({"op": "status", "args": {}, "config": cfg}),
            },
            "test",
            &state,
            &computer,
            &abort,
            dir.path(),
            None,
        );
        assert!(status_resp.ok, "{:?}", status_resp.error);

        // Release Worker A's lock -> Worker B proceeds cleanly.
        drop(held);
        let b_resp = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker B should complete after lock release");
        assert!(b_resp.ok, "{:?}", b_resp.error);
        worker_b.join().unwrap();

        // Trigger abort while lock is held -> queued mutating RPC aborts immediately once unblocked.
        let held2 = computer.desktop_mutation_lock.lock();
        let (abort_tx, abort_rx) = std::sync::mpsc::channel();
        let c_c = computer.clone();
        let s_c = state.clone();
        let a_c = abort.clone();
        let d_c = dir.path().to_path_buf();
        let cfg_c = cfg.clone();
        let worker_c = std::thread::spawn(move || {
            let resp = handle_helper_rpc_request(
                HelperRpcRequest {
                    token: "test".into(),
                    method: "cua.execute".into(),
                    params: json!({
                        "op": "type_text",
                        "args": {"text": "should-abort"},
                        "config": cfg_c,
                    }),
                },
                "test",
                &s_c,
                &c_c,
                &a_c,
                &d_c,
                None,
            );
            let _ = abort_tx.send(resp);
        });
        std::thread::sleep(Duration::from_millis(40));
        let abort_resp = handle_helper_rpc_request(
            HelperRpcRequest {
                token: "test".into(),
                method: "cua.execute".into(),
                params: json!({"op": "abort", "args": {"reason": "user takeover"}, "config": cfg}),
            },
            "test",
            &state,
            &computer,
            &abort,
            dir.path(),
            None,
        );
        assert!(abort_resp.ok);
        drop(held2);
        let c_resp = abort_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!c_resp.ok);
        assert!(c_resp.error.as_deref().unwrap_or("").contains("aborted:"));
        worker_c.join().unwrap();

        // Worker A waiting on interactive app approval MUST NOT hold desktop_mutation_lock or
        // stall Worker B targeting an already-approved app.
        abort.reset();
        let mut approval_cfg = cfg.clone();
        approval_cfg.computer_use.require_app_approval = true;
        computer.approvals.approve("Notes");
        let (wait_tx, wait_rx) = std::sync::mpsc::channel();
        let c_wait = computer.clone();
        let s_wait = state.clone();
        let a_wait = abort.clone();
        let d_wait = dir.path().to_path_buf();
        let cfg_wait = approval_cfg.clone();
        let waiting_worker = std::thread::spawn(move || {
            let resp = handle_helper_rpc_request(
                HelperRpcRequest {
                    token: "test".into(),
                    method: "cua.execute".into(),
                    params: json!({
                        "op": "click",
                        "args": {"x": 640, "y": 45, "wait_for_approval_ms": 2000},
                        "config": cfg_wait,
                    }),
                },
                "test",
                &s_wait,
                &c_wait,
                &a_wait,
                &d_wait,
                None,
            );
            let _ = wait_tx.send(resp);
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !computer
            .approvals
            .snapshot()
            .pending
            .iter()
            .any(|id| id == "com.apple.safari")
        {
            assert!(
                Instant::now() < until,
                "worker A did not enter approval wait"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // Worker B targeting already-approved Notes must complete immediately while Worker A waits.
        let fast_resp = handle_helper_rpc_request(
            HelperRpcRequest {
                token: "test".into(),
                method: "cua.execute".into(),
                params: json!({
                    "op": "type_text",
                    "args": {"app": "Notes", "text": "approved-fast"},
                    "config": approval_cfg,
                }),
            },
            "test",
            &state,
            &computer,
            &abort,
            dir.path(),
            None,
        );
        assert!(fast_resp.ok, "{:?}", fast_resp.error);
        computer.approvals.deny("com.apple.safari");
        let a_resp = wait_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!a_resp.ok);
        waiting_worker.join().unwrap();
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
                    protocol_version: CUA_HELPER_PROTOCOL_VERSION,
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
