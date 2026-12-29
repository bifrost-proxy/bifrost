use std::process::Command;
use std::time::Duration;

use core_foundation::array::CFArray;
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::string::CFString;
use serde_json::{json, Value};

use crate::computer::macos::{
    _AXUIElementGetWindow, ax_bool_attr, ax_bounds, ax_copy_attr, ax_perform_str_action_rc,
    ax_set_bool_attr_rc, ax_string_attr, require_accessibility, AXUIElementCreateApplication,
    AXUIElementRef, AXUIElementSetAttributeValue, AXValueCreate, CGPoint, CGSize,
    MacOsComputerBackend, K_AX_VALUE_CGPOINT_TYPE, K_AX_VALUE_CGSIZE_TYPE,
};
use crate::computer::macos_objc;
use crate::computer::macos_overlay::activate_open_command_args;
use crate::computer::ComputerBackend;
use crate::config::{AutomationError, Result};
use crate::error::classify_macos_ax_error;

fn ax_err(op: &str, attr_or_action: &str, rc: i32) -> AutomationError {
    let (code, label, hint, retryable) = classify_macos_ax_error(rc);
    AutomationError::coded(
        code,
        "computer_use",
        format!("{op} '{attr_or_action}' failed ({label}, AXError={rc})"),
        hint,
        retryable,
        Some(json!({ "ax_error": rc, "ax_label": label, "attribute": attr_or_action })),
    )
}

pub(crate) fn activate_app_macos(app: &str) -> Result<()> {
    if macos_objc::activate_running_application(app) {
        return Ok(());
    }
    let mut last_detail = String::new();
    for (flag, arg) in activate_open_command_args(app) {
        let output = Command::new("open").args([flag, arg]).output()?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        last_detail = if stderr.is_empty() {
            format!("exit {}", output.status)
        } else {
            stderr.chars().take(200).collect()
        };
    }
    Err(AutomationError::coded(
        "APP_NOT_FOUND",
        "not_found",
        format!("failed to activate application '{app}': {last_detail}"),
        "Call `computer apps --include-installed` to verify the application name or bundle ID.",
        false,
        Some(json!({ "app": app })),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn manage_window_with_action_macos(
    backend: &MacOsComputerBackend,
    window_id: Option<u64>,
    app: Option<&str>,
    focus: bool,
    x: Option<f64>,
    y: Option<f64>,
    width: Option<f64>,
    height: Option<f64>,
    action: Option<&str>,
) -> Result<Value> {
    require_accessibility()?;

    let windows = backend.list_windows()?;
    let matched_summary = window_id.and_then(|wid| windows.iter().find(|w| w.id == wid));
    if let Some(wid) = window_id {
        if matched_summary.is_none() && app.is_none() {
            return Err(AutomationError::coded(
                "WINDOW_NOT_FOUND",
                "not_found",
                format!("window_id {wid} was not found among visible windows"),
                "Call `computer windows` to list currently visible windows and their `window_id`.",
                true,
                Some(json!({ "window_id": wid })),
            ));
        }
    }

    let target_pid = if let Some(w) = matched_summary {
        w.pid
    } else if let Some(a) = app {
        backend.resolve_app_pid_pub(a).ok_or_else(|| {
            AutomationError::coded(
                "APP_NOT_FOUND",
                "not_found",
                format!("no running application matching '{a}' found for window_manage"),
                "Call `computer apps` or `computer launch_app` before managing its window.",
                true,
                Some(json!({ "app": a })),
            )
        })?
    } else {
        macos_objc::frontmost_application()
            .map(|a| a.pid)
            .ok_or_else(|| {
                AutomationError::NotFound(
                    "no frontmost application found for window_manage".to_string(),
                )
            })?
    };

    // SAFETY: Creates owned AXUIElementRef for target PID; released before returning.
    let app_ref = unsafe { AXUIElementCreateApplication(target_pid as i32) };
    if app_ref.is_null() {
        return Err(AutomationError::ComputerUse(format!(
            "failed to create AXUIElement for pid {target_pid}"
        )));
    }

    let Some(ax_windows_raw) = ax_copy_attr(app_ref, "AXWindows") else {
        unsafe { CFRelease(app_ref.cast()) };
        return Err(AutomationError::NotFound(format!(
            "application pid {target_pid} exposes no AXWindows"
        )));
    };
    // SAFETY: Owned CFArray of AXUIElementRef windows.
    let ax_windows: CFArray<CFType> =
        unsafe { CFArray::wrap_under_create_rule(ax_windows_raw.cast()) };

    let mut selected: Option<(AXUIElementRef, Option<u64>)> = None;
    if let Some(target_wid) = window_id {
        for win in ax_windows.iter() {
            let win_ref = win.as_CFTypeRef() as AXUIElementRef;
            let mut wnum: u32 = 0;
            // SAFETY: Private Apple SPI returning CGWindowID for an AXUIElement window.
            if unsafe { _AXUIElementGetWindow(win_ref, &mut wnum) } == 0
                && wnum as u64 == target_wid
            {
                selected = Some((win_ref, Some(target_wid)));
                break;
            }
        }
        if selected.is_none() {
            if let Some(summary) = matched_summary {
                for win in ax_windows.iter() {
                    let win_ref = win.as_CFTypeRef() as AXUIElementRef;
                    if ax_string_attr(win_ref, "AXTitle").as_deref() == Some(&summary.title) {
                        selected = Some((win_ref, Some(target_wid)));
                        break;
                    }
                }
            }
        }
        // Strict window_id matching: NEVER silently fall back to the first window!
        if selected.is_none() {
            drop(ax_windows);
            unsafe { CFRelease(app_ref.cast()) };
            return Err(AutomationError::coded(
                "WINDOW_NOT_FOUND",
                "not_found",
                format!("window_id {target_wid} was not found in AXWindows for pid {target_pid}"),
                "Call `computer windows` to verify the current `window_id`.",
                true,
                Some(json!({ "window_id": target_wid, "pid": target_pid })),
            ));
        }
    } else if let Some(first) = ax_windows.iter().next() {
        let win_ref = first.as_CFTypeRef() as AXUIElementRef;
        let mut wnum: u32 = 0;
        let wid =
            (unsafe { _AXUIElementGetWindow(win_ref, &mut wnum) } == 0).then_some(wnum as u64);
        selected = Some((win_ref, wid));
    }

    let Some((win_ref, resolved_wid)) = selected else {
        drop(ax_windows);
        unsafe { CFRelease(app_ref.cast()) };
        return Err(AutomationError::NotFound(format!(
            "no matching AX window found for pid {target_pid}"
        )));
    };

    let mut warnings: Vec<String> = Vec::new();
    let mut unminimized = false;
    let was_minimized = ax_bool_attr(win_ref, "AXMinimized").unwrap_or(false);
    if should_unminimize_before_manage(
        was_minimized,
        focus,
        x.is_some() || y.is_some() || width.is_some() || height.is_some(),
        action,
    ) {
        let unmin_rc = ax_set_bool_attr_rc(win_ref, "AXMinimized", false);
        if unmin_rc == 0 {
            unminimized = wait_for_window_unminimize(
                &mut || ax_bool_attr(win_ref, "AXMinimized"),
                &mut std::thread::sleep,
            );
        } else {
            warnings.push(format!("AXMinimized(false) failed (AXError={unmin_rc})"));
        }
    }
    let mut focus_applied = false;
    if focus {
        let app_activated = macos_objc::activate_running_application_by_pid(target_pid);
        let raise_rc = ax_perform_str_action_rc(win_ref, "AXRaise");
        let main_rc = ax_set_bool_attr_rc(win_ref, "AXMain", true);
        if raise_rc != 0 {
            warnings.push(format!("AXRaise failed (AXError={raise_rc})"));
        }
        if main_rc != 0 {
            warnings.push(format!("AXMain failed (AXError={main_rc})"));
        }
        focus_applied = app_activated && (raise_rc == 0 || main_rc == 0);
        if !focus_applied && x.is_none() && width.is_none() && action.is_none() {
            let err_rc = if raise_rc != 0 { raise_rc } else { main_rc };
            drop(ax_windows);
            unsafe { CFRelease(app_ref.cast()) };
            if err_rc != 0 {
                return Err(ax_err("window_manage focus", "AXRaise/AXMain", err_rc));
            }
            return Err(AutomationError::coded(
                "WINDOW_FOCUS_FAILED",
                "computer_use",
                format!("window_manage focus failed to activate application pid {target_pid}"),
                "Verify the application is still running and call `computer activate` first.",
                true,
                Some(json!({ "pid": target_pid, "window_id": resolved_wid.or(window_id) })),
            ));
        }
    }

    let requested_pos = x.zip(y);
    let requested_size = width.zip(height);
    if let Err(err) = apply_ax_window_geometry(win_ref, requested_pos, requested_size) {
        drop(ax_windows);
        unsafe { CFRelease(app_ref.cast()) };
        return Err(err);
    }

    match action {
        Some("minimize") => {
            let rc = ax_set_bool_attr_rc(win_ref, "AXMinimized", true);
            if rc != 0 {
                drop(ax_windows);
                unsafe { CFRelease(app_ref.cast()) };
                return Err(ax_err("window_manage", "AXMinimized", rc));
            }
        }
        Some("fullscreen") => {
            let rc = ax_set_bool_attr_rc(win_ref, "AXFullScreen", true);
            if rc != 0 {
                drop(ax_windows);
                unsafe { CFRelease(app_ref.cast()) };
                return Err(ax_err("window_manage", "AXFullScreen", rc));
            }
        }
        Some("close") => {
            let Some(btn_raw) = ax_copy_attr(win_ref, "AXCloseButton") else {
                drop(ax_windows);
                unsafe { CFRelease(app_ref.cast()) };
                return Err(AutomationError::coded(
                    "AX_ATTRIBUTE_UNSUPPORTED",
                    "computer_use",
                    format!("window {resolved_wid:?} does not expose AXCloseButton"),
                    "Focus the window and send `press_key` with `Super+w` instead.",
                    false,
                    Some(json!({ "window_id": resolved_wid.or(window_id) })),
                ));
            };
            let rc = ax_perform_str_action_rc(btn_raw as AXUIElementRef, "AXPress");
            // SAFETY: Releases owned AXCloseButton reference.
            unsafe { CFRelease(btn_raw) };
            if rc != 0 {
                drop(ax_windows);
                unsafe { CFRelease(app_ref.cast()) };
                return Err(ax_err("window_manage close", "AXCloseButton.AXPress", rc));
            }
        }
        _ => {}
    }

    let resp = finalize_ax_window_manage(
        win_ref,
        WindowManageMeta {
            window_id: resolved_wid.or(window_id),
            pid: target_pid,
            focused: focus_applied,
            unminimized,
            action,
            requested_pos,
            requested_size,
        },
        warnings,
    );
    drop(ax_windows);
    unsafe { CFRelease(app_ref.cast()) };
    Ok(resp)
}

fn set_ax_position_point(win_ref: AXUIElementRef, px: f64, py: f64) -> i32 {
    let pt = CGPoint { x: px, y: py };
    // SAFETY: Creates owned AXValueRef for CGPoint, sets AXPosition, then releases it.
    unsafe {
        let val = AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&pt as *const CGPoint).cast());
        if val.is_null() {
            return -25200;
        }
        let attr = CFString::new("AXPosition");
        let rc = AXUIElementSetAttributeValue(
            win_ref,
            attr.as_concrete_TypeRef() as CFTypeRef,
            val as CFTypeRef,
        );
        CFRelease(val.cast());
        rc
    }
}

fn set_ax_size(win_ref: AXUIElementRef, w: f64, h: f64) -> i32 {
    let sz = CGSize {
        width: w,
        height: h,
    };
    // SAFETY: Creates owned AXValueRef for CGSize, sets AXSize, then releases it.
    unsafe {
        let val = AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&sz as *const CGSize).cast());
        if val.is_null() {
            return -25200;
        }
        let attr = CFString::new("AXSize");
        let rc = AXUIElementSetAttributeValue(
            win_ref,
            attr.as_concrete_TypeRef() as CFTypeRef,
            val as CFTypeRef,
        );
        CFRelease(val.cast());
        rc
    }
}

const WINDOW_MOVE_TOLERANCE_PX: f64 = 20.0;
const WINDOW_SIZE_TOLERANCE_PX: f64 = 10.0;
/// 60Hz frame-aware poll step (>16.67ms) so consecutive reads cross display frame boundaries
/// instead of mistaking two samples within the same animation frame for a settled/clamped size.
const SIZE_SETTLE_POLL_STEP: Duration = Duration::from_millis(20);
/// Continuous stability window required before declaring a non-target size clamped (~3.6 frames at 60Hz).
const SIZE_SETTLE_STABLE_DURATION: Duration = Duration::from_millis(60);
/// Bounded 240ms ceiling between `AXSize` and `AXPosition` for AppKit animated resizes.
const SIZE_SETTLE_MAX_POLLS: usize = 12;
const UNMINIMIZE_SETTLE_POLL_STEP: Duration = Duration::from_millis(20);
const UNMINIMIZE_SETTLE_MAX_POLLS: usize = 10; // bounded 200ms wait for Dock restore

pub(crate) struct WindowGeometryReconcile {
    pub bounds: Option<crate::ax::AxRect>,
    pub moved: Option<bool>,
    pub resized: Option<bool>,
    pub warnings: Vec<String>,
}

pub(crate) fn window_move_mismatch(
    requested_x: f64,
    requested_y: f64,
    actual: Option<&crate::ax::AxRect>,
) -> Option<(f64, f64)> {
    let b = actual?;
    if (b.x - requested_x).abs() > WINDOW_MOVE_TOLERANCE_PX
        || (b.y - requested_y).abs() > WINDOW_MOVE_TOLERANCE_PX
    {
        Some((b.x, b.y))
    } else {
        None
    }
}

pub(crate) fn window_size_mismatch(
    requested_w: f64,
    requested_h: f64,
    actual: Option<&crate::ax::AxRect>,
) -> Option<(f64, f64)> {
    let b = actual?;
    if (b.width - requested_w).abs() > WINDOW_SIZE_TOLERANCE_PX
        || (b.height - requested_h).abs() > WINDOW_SIZE_TOLERANCE_PX
    {
        Some((b.width, b.height))
    } else {
        None
    }
}

/// Applies `AXSize` before `AXPosition` with a bounded size-settle wait when both are requested,
/// preventing AppKit windows from discarding a pending `AXSize` when `AXPosition` arrives
/// back-to-back in the same run-loop turn.
fn apply_ax_window_geometry(
    win_ref: AXUIElementRef,
    requested_pos: Option<(f64, f64)>,
    requested_size: Option<(f64, f64)>,
) -> Result<()> {
    apply_window_geometry_with(
        requested_pos,
        requested_size,
        |w, h| set_ax_size(win_ref, w, h),
        |px, py| set_ax_position_point(win_ref, px, py),
        || ax_bounds(win_ref),
        std::thread::sleep,
    )
}

fn reconcile_ax_window_geometry(
    win_ref: AXUIElementRef,
    requested_pos: Option<(f64, f64)>,
    requested_size: Option<(f64, f64)>,
    initial_bounds: Option<crate::ax::AxRect>,
) -> WindowGeometryReconcile {
    reconcile_window_geometry_with_hooks(
        requested_pos,
        requested_size,
        initial_bounds,
        std::thread::sleep,
        |w, h| set_ax_size(win_ref, w, h),
        |px, py| set_ax_position_point(win_ref, px, py),
        || ax_bounds(win_ref),
    )
}

struct WindowManageMeta<'a> {
    window_id: Option<u64>,
    pid: u32,
    focused: bool,
    unminimized: bool,
    action: Option<&'a str>,
    requested_pos: Option<(f64, f64)>,
    requested_size: Option<(f64, f64)>,
}

fn finalize_ax_window_manage(
    win_ref: AXUIElementRef,
    meta: WindowManageMeta<'_>,
    warnings: Vec<String>,
) -> Value {
    let reconciled = reconcile_ax_window_geometry(
        win_ref,
        meta.requested_pos,
        meta.requested_size,
        ax_bounds(win_ref),
    );
    let title = ax_string_attr(win_ref, "AXTitle");
    build_window_manage_response(
        meta.window_id,
        meta.pid,
        title,
        meta.focused,
        meta.unminimized,
        meta.action,
        reconciled,
        warnings,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_window_manage_response(
    window_id: Option<u64>,
    pid: u32,
    title: Option<String>,
    focused: bool,
    unminimized: bool,
    action: Option<&str>,
    reconciled: WindowGeometryReconcile,
    mut warnings: Vec<String>,
) -> Value {
    warnings.extend(reconciled.warnings);
    let mut win_obj = json!({
        "window_id": window_id,
        "pid": pid,
        "title": title,
        "focused": focused,
        "action": action,
        "bounds": reconciled.bounds,
    });
    if unminimized {
        win_obj["unminimized"] = json!(true);
    }
    if let Some(m) = reconciled.moved {
        win_obj["moved"] = json!(m);
    }
    if let Some(r) = reconciled.resized {
        win_obj["resized"] = json!(r);
    }
    if !warnings.is_empty() {
        win_obj["warnings"] = json!(warnings);
    }
    json!({ "window": win_obj })
}

pub(crate) fn should_unminimize_before_manage(
    was_minimized: bool,
    focus: bool,
    has_geometry: bool,
    action: Option<&str>,
) -> bool {
    if !was_minimized || matches!(action, Some("minimize" | "close")) {
        return false;
    }
    focus || has_geometry || matches!(action, Some("unminimize" | "restore" | "fullscreen"))
}

pub(crate) fn wait_for_window_unminimize(
    read_minimized: &mut impl FnMut() -> Option<bool>,
    sleep: &mut impl FnMut(Duration),
) -> bool {
    for _ in 0..UNMINIMIZE_SETTLE_MAX_POLLS {
        if read_minimized() == Some(false) {
            return true;
        }
        sleep(UNMINIMIZE_SETTLE_POLL_STEP);
    }
    read_minimized() != Some(true)
}

/// Polls `read_bounds` with bounded short steps after `AXSize` so AppKit commits the resized
/// frame before a subsequent `AXPosition` arrives. Stops early as soon as the size converges,
/// stabilizes at a clamped size away from `before`, or bounds become unreadable.
pub(crate) fn wait_for_window_size_settle(
    before: Option<&crate::ax::AxRect>,
    target_w: f64,
    target_h: f64,
    read_bounds: &mut impl FnMut() -> Option<crate::ax::AxRect>,
    sleep: &mut impl FnMut(Duration),
) -> Option<crate::ax::AxRect> {
    if let Some(b) = before {
        if (b.width - target_w).abs() < 1.0 && (b.height - target_h).abs() < 1.0 {
            return Some(b.clone());
        }
    }
    let mut last_changed: Option<(f64, f64)> = None;
    let mut stable_elapsed = Duration::ZERO;
    let mut latest = None;
    for _ in 0..SIZE_SETTLE_MAX_POLLS {
        sleep(SIZE_SETTLE_POLL_STEP);
        let Some(cur) = read_bounds() else {
            break;
        };
        latest = Some(cur.clone());
        // Target reached -> exit immediately without waiting out stability window.
        if window_size_mismatch(target_w, target_h, Some(&cur)).is_none() {
            break;
        }
        if let Some(b) = before {
            let changed_from_before =
                (cur.width - b.width).abs() >= 1.0 || (cur.height - b.height).abs() >= 1.0;
            if changed_from_before {
                if let Some((lw, lh)) = last_changed {
                    if (cur.width - lw).abs() < 1.0 && (cur.height - lh).abs() < 1.0 {
                        stable_elapsed += SIZE_SETTLE_POLL_STEP;
                        if stable_elapsed >= SIZE_SETTLE_STABLE_DURATION {
                            break;
                        }
                    } else {
                        last_changed = Some((cur.width, cur.height));
                        stable_elapsed = Duration::ZERO;
                    }
                } else {
                    last_changed = Some((cur.width, cur.height));
                    stable_elapsed = Duration::ZERO;
                }
            }
        }
    }
    latest
}

pub(crate) fn apply_window_geometry_with(
    requested_pos: Option<(f64, f64)>,
    requested_size: Option<(f64, f64)>,
    mut set_size: impl FnMut(f64, f64) -> i32,
    mut set_pos: impl FnMut(f64, f64) -> i32,
    mut read_bounds: impl FnMut() -> Option<crate::ax::AxRect>,
    mut sleep: impl FnMut(Duration),
) -> Result<()> {
    if let Some((w, h)) = requested_size {
        let before = if requested_pos.is_some() {
            read_bounds()
        } else {
            None
        };
        let rc = set_size(w, h);
        if rc != 0 {
            return Err(ax_err("window_manage resize", "AXSize", rc));
        }
        if requested_pos.is_some() {
            let _ =
                wait_for_window_size_settle(before.as_ref(), w, h, &mut read_bounds, &mut sleep);
        }
    }
    if let Some((px, py)) = requested_pos {
        let rc = set_pos(px, py);
        if rc != 0 {
            return Err(ax_err("window_manage move", "AXPosition", rc));
        }
    }
    Ok(())
}

pub(crate) fn reconcile_window_geometry_with_hooks(
    requested_pos: Option<(f64, f64)>,
    requested_size: Option<(f64, f64)>,
    initial_bounds: Option<crate::ax::AxRect>,
    mut sleep: impl FnMut(Duration),
    mut set_size: impl FnMut(f64, f64) -> i32,
    mut set_pos: impl FnMut(f64, f64) -> i32,
    mut read_bounds: impl FnMut() -> Option<crate::ax::AxRect>,
) -> WindowGeometryReconcile {
    if requested_pos.is_none() && requested_size.is_none() {
        return WindowGeometryReconcile {
            bounds: initial_bounds,
            moved: None,
            resized: None,
            warnings: Vec::new(),
        };
    }
    reconcile_window_geometry_with(
        requested_pos,
        requested_size,
        initial_bounds.clone(),
        || {
            sleep(Duration::from_millis(30));
            let current = read_bounds();
            let ref_bounds = current.as_ref().or(initial_bounds.as_ref());
            let size_mismatched = requested_size
                .is_some_and(|(w, h)| window_size_mismatch(w, h, ref_bounds).is_some());
            let pos_mismatched = requested_pos
                .is_some_and(|(px, py)| window_move_mismatch(px, py, ref_bounds).is_some());
            if !size_mismatched && !pos_mismatched && current.is_some() {
                return current;
            }
            if size_mismatched {
                if let Some((w, h)) = requested_size {
                    let _ = set_size(w, h);
                    let _ =
                        wait_for_window_size_settle(ref_bounds, w, h, &mut read_bounds, &mut sleep);
                }
                if let Some((px, py)) = requested_pos {
                    let _ = set_pos(px, py);
                }
            } else if pos_mismatched {
                if let Some((px, py)) = requested_pos {
                    let _ = set_pos(px, py);
                }
            }
            read_bounds()
        },
    )
}

pub(crate) fn reconcile_window_geometry_with(
    requested_pos: Option<(f64, f64)>,
    requested_size: Option<(f64, f64)>,
    initial_bounds: Option<crate::ax::AxRect>,
    retry: impl FnOnce() -> Option<crate::ax::AxRect>,
) -> WindowGeometryReconcile {
    let needs_retry = requested_pos
        .is_some_and(|(px, py)| window_move_mismatch(px, py, initial_bounds.as_ref()).is_some())
        || requested_size
            .is_some_and(|(w, h)| window_size_mismatch(w, h, initial_bounds.as_ref()).is_some());
    let final_bounds = if needs_retry { retry() } else { initial_bounds };

    let mut warnings = Vec::new();
    let moved = requested_pos.map(|(px, py)| {
        if let Some((ax, ay)) = window_move_mismatch(px, py, final_bounds.as_ref()) {
            warnings.push(format!(
                "AXPosition returned success but window remained at ({ax:.1}, {ay:.1}) instead of requested ({px:.1}, {py:.1}); macOS may have clamped cross-display or cross-Space movement"
            ));
            false
        } else {
            true
        }
    });
    let resized = requested_size.map(|(w, h)| {
        if let Some((aw, ah)) = window_size_mismatch(w, h, final_bounds.as_ref()) {
            warnings.push(format!(
                "AXSize returned success but window remained {aw:.1}x{ah:.1} instead of requested {w:.1}x{h:.1}; application may enforce min/max size constraints"
            ));
            false
        } else {
            true
        }
    });

    WindowGeometryReconcile {
        bounds: final_bounds,
        moved,
        resized,
        warnings,
    }
}

#[cfg(test)]
pub(crate) fn reconcile_window_move_with(
    px: f64,
    py: f64,
    initial_bounds: Option<crate::ax::AxRect>,
    retry: impl FnOnce() -> Option<crate::ax::AxRect>,
) -> (Option<crate::ax::AxRect>, bool, Option<String>) {
    let res = reconcile_window_geometry_with(Some((px, py)), None, initial_bounds, retry);
    (
        res.bounds,
        res.moved.unwrap_or(true),
        res.warnings.into_iter().next(),
    )
}

#[cfg(test)]
mod window_move_tests {
    use super::*;
    use crate::ax::AxRect;

    #[test]
    fn detects_clamped_cross_display_window_move() {
        let landed = AxRect {
            x: 300.0,
            y: 155.0,
            width: 520.0,
            height: 360.0,
        };
        assert_eq!(window_move_mismatch(300.0, 150.0, Some(&landed)), None);

        let clamped = AxRect {
            x: -694.0,
            y: 148.0,
            width: 520.0,
            height: 360.0,
        };
        assert_eq!(
            window_move_mismatch(300.0, 150.0, Some(&clamped)),
            Some((-694.0, 148.0))
        );
        assert_eq!(window_move_mismatch(300.0, 150.0, None), None);

        // Reconcile: already landed -> no retry.
        let (_, ok1, warn1) =
            reconcile_window_move_with(300.0, 150.0, Some(landed.clone()), || {
                panic!("retry must not run when already landed")
            });
        assert!(ok1 && warn1.is_none());

        // Reconcile: clamped initially, retry succeeds.
        let (b2, ok2, warn2) =
            reconcile_window_move_with(300.0, 150.0, Some(clamped.clone()), || {
                Some(landed.clone())
            });
        assert!(ok2 && warn2.is_none() && b2 == Some(landed));

        // Reconcile: clamped even after retry -> moved=false + clear warning.
        assert_ne!(set_ax_position_point(std::ptr::null_mut(), 0.0, 0.0), 0);
        let (_, ok3, warn3) =
            reconcile_window_move_with(300.0, 150.0, Some(clamped.clone()), || Some(clamped));
        assert!(!ok3);
        assert!(warn3.unwrap().contains("remained at (-694.0, 148.0)"));
    }

    #[test]
    fn reconciles_simultaneous_move_and_resize_convergence_and_reports_size_mismatch() {
        let half_converged = AxRect {
            x: 180.0,
            y: 109.0,
            width: 607.0,
            height: 391.0,
        };
        let target = AxRect {
            x: 180.0,
            y: 140.0,
            width: 560.0,
            height: 360.0,
        };
        assert_eq!(
            window_size_mismatch(560.0, 360.0, Some(&half_converged)),
            Some((607.0, 391.0))
        );
        assert_eq!(window_size_mismatch(560.0, 360.0, Some(&target)), None);
        assert_eq!(window_size_mismatch(560.0, 360.0, None), None);
        assert_ne!(set_ax_size(std::ptr::null_mut(), 560.0, 360.0), 0);

        // Retry triggered when size half-converges -> converges cleanly on second pass.
        let mut retried = false;
        let ok = reconcile_window_geometry_with(
            Some((180.0, 140.0)),
            Some((560.0, 360.0)),
            Some(half_converged.clone()),
            || {
                retried = true;
                Some(target.clone())
            },
        );
        assert!(retried);
        assert_eq!(ok.moved, Some(true));
        assert_eq!(ok.resized, Some(true));
        assert!(ok.warnings.is_empty());
        assert_eq!(ok.bounds, Some(target.clone()));

        // Already converged -> no retry.
        let no_retry = reconcile_window_geometry_with(
            Some((180.0, 140.0)),
            Some((560.0, 360.0)),
            Some(target.clone()),
            || panic!("must not retry when both position and size match"),
        );
        assert_eq!(no_retry.moved, Some(true));
        assert_eq!(no_retry.resized, Some(true));
        assert!(no_retry.warnings.is_empty());

        // Still mismatched after retry -> resized=false + clear AXSize warning.
        let clamped_size = AxRect {
            x: 180.0,
            y: 140.0,
            width: 600.0,
            height: 390.0,
        };
        let failed = reconcile_window_geometry_with(
            Some((180.0, 140.0)),
            Some((560.0, 360.0)),
            Some(clamped_size.clone()),
            || Some(clamped_size),
        );
        assert_eq!(failed.moved, Some(true));
        assert_eq!(failed.resized, Some(false));
        assert_eq!(failed.warnings.len(), 1);
        assert!(failed.warnings[0].contains("600.0x390.0"));
        assert!(failed.warnings[0].contains("560.0x360.0"));

        // Verify AXSize is applied strictly before AXPosition with bounded settle polling.
        let order = std::cell::RefCell::new(Vec::new());
        let poll_idx = std::cell::Cell::new(0usize);
        let initial_old = AxRect {
            x: 242.0,
            y: 107.0,
            width: 656.0,
            height: 422.0,
        };
        let resized_not_moved = AxRect {
            x: 242.0,
            y: 107.0,
            width: 560.0,
            height: 360.0,
        };
        apply_window_geometry_with(
            Some((180.0, 140.0)),
            Some((560.0, 360.0)),
            |w, h| {
                order.borrow_mut().push(format!("size:{w}x{h}"));
                0
            },
            |x, y| {
                order.borrow_mut().push(format!("pos:{x},{y}"));
                0
            },
            || {
                let idx = poll_idx.get();
                poll_idx.set(idx + 1);
                // 0 = before size, 1 = still old size (async AppKit), 2 = converged!
                if idx < 2 {
                    Some(initial_old.clone())
                } else {
                    Some(resized_not_moved.clone())
                }
            },
            |d| {
                order
                    .borrow_mut()
                    .push(format!("sleep:{}ms", d.as_millis()))
            },
        )
        .unwrap();
        assert_eq!(
            *order.borrow(),
            vec!["size:560x360", "sleep:20ms", "sleep:20ms", "pos:180,140"]
        );
        assert!(apply_window_geometry_with(
            None,
            Some((560.0, 360.0)),
            |_, _| -25200,
            |_, _| 0,
            || None,
            |_| {},
        )
        .is_err());
        assert!(apply_window_geometry_with(
            Some((10.0, 20.0)),
            None,
            |_, _| 0,
            |_, _| -25200,
            || None,
            |_| {},
        )
        .is_err());

        // Hooks reconcile: no-op when neither pos nor size requested.
        let noop = reconcile_window_geometry_with_hooks(
            None,
            None,
            Some(target.clone()),
            |_| panic!("no sleep"),
            |_, _| 0,
            |_, _| 0,
            || None,
        );
        assert!(noop.moved.is_none() && noop.resized.is_none() && noop.warnings.is_empty());

        // Hooks reconcile: size+pos mismatch sleeps 30ms, re-applies size -> settle -> pos, reads final bounds.
        let retry_steps = std::cell::RefCell::new(Vec::new());
        let retry_reads = std::cell::Cell::new(0usize);
        let retried_res = reconcile_window_geometry_with_hooks(
            Some((180.0, 140.0)),
            Some((560.0, 360.0)),
            Some(half_converged.clone()),
            |d| {
                retry_steps
                    .borrow_mut()
                    .push(format!("sleep:{}", d.as_millis()))
            },
            |_, _| {
                retry_steps.borrow_mut().push("size".to_string());
                0
            },
            |_, _| {
                retry_steps.borrow_mut().push("pos".to_string());
                0
            },
            || {
                let n = retry_reads.get();
                retry_reads.set(n + 1);
                if n == 0 {
                    // Still half-converged after initial 30ms sleep.
                    Some(half_converged.clone())
                } else {
                    Some(target.clone())
                }
            },
        );
        assert_eq!(
            *retry_steps.borrow(),
            vec!["sleep:30", "size", "sleep:20", "pos"]
        );
        assert_eq!(retried_res.moved, Some(true));
        assert_eq!(retried_res.resized, Some(true));
        assert!(retried_res.warnings.is_empty());

        // Exercise AX wrapper helpers safely with a null AXUIElementRef.
        assert!(apply_ax_window_geometry(std::ptr::null_mut(), None, None).is_ok());
        assert!(
            apply_ax_window_geometry(std::ptr::null_mut(), None, Some((560.0, 360.0))).is_err()
        );
        assert!(
            apply_ax_window_geometry(std::ptr::null_mut(), Some((180.0, 140.0)), None).is_err()
        );
        let null_rec = reconcile_ax_window_geometry(
            std::ptr::null_mut(),
            Some((180.0, 140.0)),
            Some((560.0, 360.0)),
            Some(AxRect {
                x: 180.0,
                y: 109.0,
                width: 607.0,
                height: 391.0,
            }),
        );
        assert!(null_rec.bounds.is_none());
        let resp = build_window_manage_response(
            Some(42),
            1234,
            Some("TextEdit".into()),
            true,
            false,
            None,
            failed,
            vec![],
        );
        assert_eq!(resp["window"]["moved"], true);
        assert_eq!(resp["window"]["resized"], false);
        assert!(resp["window"]["warnings"].is_array());
        let fin = finalize_ax_window_manage(
            std::ptr::null_mut(),
            WindowManageMeta {
                window_id: Some(42),
                pid: 1234,
                unminimized: false,
                focused: false,
                action: None,
                requested_pos: None,
                requested_size: None,
            },
            vec![],
        );
        assert_eq!(fin["window"]["window_id"], 42);
    }

    #[test]
    fn simultaneous_move_and_resize_settle_handles_async_clamp_noop_and_cross_display() {
        let initial = AxRect {
            x: 242.0,
            y: 107.0,
            width: 656.0,
            height: 422.0,
        };

        // 1. Already at target size: zero settle sleep before AXPosition.
        let mut sleeps = 0usize;
        let settled_noop = wait_for_window_size_settle(
            Some(&initial),
            656.0,
            422.0,
            &mut || panic!("must not poll when size already matches"),
            &mut |_| sleeps += 1,
        );
        assert_eq!(sleeps, 0);
        assert_eq!(settled_noop, Some(initial.clone()));

        // 2. Clamped app min-size: stops early once changed size stabilizes across two polls.
        let clamped_min = AxRect {
            x: 242.0,
            y: 107.0,
            width: 400.0,
            height: 300.0,
        };
        let mut clamp_sleeps = 0usize;
        let settled_clamp = wait_for_window_size_settle(
            Some(&initial),
            200.0,
            100.0,
            &mut || Some(clamped_min.clone()),
            &mut |_| clamp_sleeps += 1,
        );
        assert_eq!(clamp_sleeps, 4);
        assert_eq!(settled_clamp, Some(clamped_min));

        // 3. Window refuses to resize at all: strictly bounded by SIZE_SETTLE_MAX_POLLS (240ms).
        let mut max_sleeps = 0usize;
        let settled_stuck = wait_for_window_size_settle(
            Some(&initial),
            500.0,
            300.0,
            &mut || Some(initial.clone()),
            &mut |_| max_sleeps += 1,
        );
        assert_eq!(max_sleeps, SIZE_SETTLE_MAX_POLLS);
        assert_eq!(settled_stuck, Some(initial.clone()));

        // 4. Unreadable bounds breaks immediately after first poll instead of spinning.
        let mut none_sleeps = 0usize;
        assert_eq!(
            wait_for_window_size_settle(Some(&initial), 500.0, 300.0, &mut || None, &mut |_| {
                none_sleeps += 1
            },),
            None
        );
        assert_eq!(none_sleeps, 1);

        // 5. Reconcile cross-display move where size already converged: only re-applies AXPosition.
        let cross_before = AxRect {
            x: 1400.0,
            y: 160.0,
            width: 640.0,
            height: 440.0,
        };
        let cross_after = AxRect {
            x: 2120.0,
            y: 160.0,
            width: 640.0,
            height: 440.0,
        };
        let steps = std::cell::RefCell::new(Vec::new());
        let reads = std::cell::Cell::new(0usize);
        let cross_res = reconcile_window_geometry_with_hooks(
            Some((2120.0, 160.0)),
            Some((640.0, 440.0)),
            Some(cross_before.clone()),
            |d| steps.borrow_mut().push(format!("sleep:{}", d.as_millis())),
            |_, _| {
                steps.borrow_mut().push("size".to_string());
                0
            },
            |_, _| {
                steps.borrow_mut().push("pos".to_string());
                0
            },
            || {
                let n = reads.get();
                reads.set(n + 1);
                if n == 0 {
                    Some(cross_before.clone())
                } else {
                    Some(cross_after.clone())
                }
            },
        );
        assert_eq!(*steps.borrow(), vec!["sleep:30", "pos"]);
        assert_eq!(cross_res.moved, Some(true));
        assert_eq!(cross_res.resized, Some(true));
        assert!(cross_res.warnings.is_empty());

        // 6. Reconcile where async resize finished during the initial 30ms sleep: no redundant AX writes.
        let early_steps = std::cell::RefCell::new(Vec::new());
        let early_res = reconcile_window_geometry_with_hooks(
            Some((2120.0, 160.0)),
            Some((640.0, 440.0)),
            Some(initial),
            |d| {
                early_steps
                    .borrow_mut()
                    .push(format!("sleep:{}", d.as_millis()))
            },
            |_, _| {
                early_steps.borrow_mut().push("size".to_string());
                0
            },
            |_, _| {
                early_steps.borrow_mut().push("pos".to_string());
                0
            },
            || Some(cross_after.clone()),
        );
        assert_eq!(*early_steps.borrow(), vec!["sleep:30"]);
        assert_eq!(early_res.moved, Some(true));
        assert_eq!(early_res.resized, Some(true));
        assert!(early_res.warnings.is_empty());
    }
}
