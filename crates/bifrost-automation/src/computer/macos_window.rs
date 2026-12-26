use std::process::Command;

use core_foundation::array::CFArray;
use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
use core_foundation::string::CFString;
use serde_json::{json, Value};

use crate::computer::macos::{
    _AXUIElementGetWindow, ax_bounds, ax_copy_attr, ax_perform_str_action_rc, ax_set_bool_attr_rc,
    ax_string_attr, require_accessibility, AXUIElementCreateApplication, AXUIElementRef,
    AXUIElementSetAttributeValue, AXValueCreate, CGPoint, CGSize, MacOsComputerBackend,
    K_AX_VALUE_CGPOINT_TYPE, K_AX_VALUE_CGSIZE_TYPE,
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

    if let (Some(px), Some(py)) = (x, y) {
        let pt = CGPoint { x: px, y: py };
        // SAFETY: Creates owned AXValueRef for CGPoint, sets AXPosition, then releases it.
        let rc = unsafe {
            let val = AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&pt as *const CGPoint).cast());
            if val.is_null() {
                -25200
            } else {
                let attr = CFString::new("AXPosition");
                let rc = AXUIElementSetAttributeValue(
                    win_ref,
                    attr.as_concrete_TypeRef() as CFTypeRef,
                    val as CFTypeRef,
                );
                CFRelease(val.cast());
                rc
            }
        };
        if rc != 0 {
            drop(ax_windows);
            unsafe { CFRelease(app_ref.cast()) };
            return Err(ax_err("window_manage move", "AXPosition", rc));
        }
    }

    if let (Some(w), Some(h)) = (width, height) {
        let sz = CGSize {
            width: w,
            height: h,
        };
        // SAFETY: Creates owned AXValueRef for CGSize, sets AXSize, then releases it.
        let rc = unsafe {
            let val = AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&sz as *const CGSize).cast());
            if val.is_null() {
                -25200
            } else {
                let attr = CFString::new("AXSize");
                let rc = AXUIElementSetAttributeValue(
                    win_ref,
                    attr.as_concrete_TypeRef() as CFTypeRef,
                    val as CFTypeRef,
                );
                CFRelease(val.cast());
                rc
            }
        };
        if rc != 0 {
            drop(ax_windows);
            unsafe { CFRelease(app_ref.cast()) };
            return Err(ax_err("window_manage resize", "AXSize", rc));
        }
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

    let updated_bounds = ax_bounds(win_ref);
    let title = ax_string_attr(win_ref, "AXTitle");
    drop(ax_windows);
    unsafe { CFRelease(app_ref.cast()) };

    let mut win_obj = json!({
        "window_id": resolved_wid.or(window_id),
        "pid": target_pid,
        "title": title,
        "focused": focus_applied,
        "action": action,
        "bounds": updated_bounds,
    });
    if !warnings.is_empty() {
        win_obj["warnings"] = json!(warnings);
    }
    Ok(json!({ "window": win_obj }))
}
