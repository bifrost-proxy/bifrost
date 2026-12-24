use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{AutomationError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    Granted,
    Denied,
    Unknown,
    NotRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionItem {
    pub id: String,
    pub title: String,
    pub state: PermissionState,
    pub required_for: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_url: Option<String>,
    pub guidance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CarrierInfo {
    /// `desktop_app` when running inside `Bifrost.app`, `cli_terminal` when run from a shell.
    pub kind: String,
    pub display_name: String,
    pub executable_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionsReport {
    pub platform: String,
    pub carrier: CarrierInfo,
    pub computer_use_supported: bool,
    pub computer_use_ready: bool,
    pub items: Vec<PermissionItem>,
}

pub fn detect_carrier_from(exe_path: &Path, term_program: Option<&str>) -> CarrierInfo {
    let exe_str = exe_path.display().to_string();
    let is_cua_helper = exe_str.contains("Bifrost Computer Use.app")
        || exe_path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "BifrostComputerUse");
    if is_cua_helper {
        return CarrierInfo {
            kind: "desktop_app".to_string(),
            display_name: "Bifrost Computer Use.app".to_string(),
            executable_path: exe_str,
            warning: None,
        };
    }

    if exe_str.contains(".app/Contents/") || exe_str.contains("Bifrost.app") {
        return CarrierInfo {
            kind: "desktop_app".to_string(),
            display_name: "Bifrost.app".to_string(),
            executable_path: exe_str,
            warning: None,
        };
    }

    let terminal_name = term_program
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Terminal");
    let warning = if cfg!(target_os = "macos") {
        Some(format!(
            "Running via CLI inside '{terminal_name}'. macOS TCC permissions (Accessibility & Screen Recording) will bind to '{terminal_name}' instead of Bifrost Computer Use.app. Run `bifrost remote setup --install-helper` (or launch Bifrost Desktop) for a standalone signed TCC carrier."
        ))
    } else {
        None
    };

    CarrierInfo {
        kind: "cli_terminal".to_string(),
        display_name: terminal_name.to_string(),
        executable_path: exe_str,
        warning,
    }
}

pub fn detect_carrier() -> CarrierInfo {
    let exe = std::env::current_exe().unwrap_or_default();
    let term = std::env::var("TERM_PROGRAM").ok();
    detect_carrier_from(&exe, term.as_deref())
}

pub fn permission_settings_url(permission_id: &str) -> Result<Option<&'static str>> {
    match permission_id {
        "accessibility" => Ok(Some(
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        )),
        "screen_recording" => Ok(Some(
            "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
        )),
        "automation" => Ok(Some(
            "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation",
        )),
        _ => Err(AutomationError::InvalidArgument(format!(
            "unknown permission id '{permission_id}' (expected accessibility, screen_recording, or automation)"
        ))),
    }
}

pub fn build_permissions_report(
    platform: &str,
    carrier: CarrierInfo,
    accessibility: PermissionState,
    screen_recording: PermissionState,
    automation: PermissionState,
) -> PermissionsReport {
    if platform == "macos" {
        let helper_tip = if carrier.kind == "cli_terminal" {
            " Tip: run `bifrost remote setup --install-helper` to install the signed Bifrost Computer Use.app TCC carrier."
        } else {
            ""
        };
        let items = vec![
            PermissionItem {
                id: "accessibility".to_string(),
                title: "Accessibility (辅助功能)".to_string(),
                state: accessibility,
                required_for: "Reading app accessibility trees and dispatching mouse/keyboard actions"
                    .to_string(),
                settings_url: Some(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
                        .to_string(),
                ),
                guidance: format!(
                    "Enable '{}' in System Settings -> Privacy & Security -> Accessibility.{helper_tip}",
                    carrier.display_name
                ),
            },
            PermissionItem {
                id: "screen_recording".to_string(),
                title: "Screen Recording (屏幕录制)".to_string(),
                state: screen_recording,
                required_for: "Capturing desktop and application window screenshots".to_string(),
                settings_url: Some(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
                        .to_string(),
                ),
                guidance: format!(
                    "Enable '{}' in System Settings -> Privacy & Security -> Screen & System Audio Recording.{helper_tip}",
                    carrier.display_name
                ),
            },
            PermissionItem {
                id: "automation".to_string(),
                title: "Automation (自动化)".to_string(),
                state: automation,
                required_for: "Activating applications and coordinating window focus".to_string(),
                settings_url: Some(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation"
                        .to_string(),
                ),
                guidance: format!(
                    "Approve Automation prompts for '{}' when activating apps.",
                    carrier.display_name
                ),
            },
        ];
        let ready = accessibility == PermissionState::Granted
            && screen_recording == PermissionState::Granted;
        PermissionsReport {
            platform: platform.to_string(),
            carrier,
            computer_use_supported: true,
            computer_use_ready: ready,
            items,
        }
    } else {
        PermissionsReport {
            platform: platform.to_string(),
            carrier,
            computer_use_supported: false,
            computer_use_ready: false,
            items: vec![PermissionItem {
                id: "computer_use_platform".to_string(),
                title: "Desktop Computer Use".to_string(),
                state: PermissionState::NotRequired,
                required_for: "Native desktop automation".to_string(),
                settings_url: None,
                guidance: format!(
                    "Native Computer Use is currently implemented on macOS (detected '{platform}'). Browser Use via CDP is supported on all platforms."
                ),
            }],
        }
    }
}

pub fn probe_permissions() -> PermissionsReport {
    let carrier = detect_carrier();
    #[cfg(target_os = "macos")]
    {
        let accessibility = if macos_is_accessibility_trusted() {
            PermissionState::Granted
        } else {
            PermissionState::Denied
        };
        let screen_recording = if macos_has_screen_recording_permission() {
            PermissionState::Granted
        } else {
            PermissionState::Denied
        };
        build_permissions_report(
            "macos",
            carrier,
            accessibility,
            screen_recording,
            PermissionState::Unknown,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        build_permissions_report(
            std::env::consts::OS,
            carrier,
            PermissionState::NotRequired,
            PermissionState::NotRequired,
            PermissionState::NotRequired,
        )
    }
}

/// Opens the OS privacy settings pane for `permission_id`.
/// Honors `BIFROST_AUTOMATION_DRY_RUN_OPEN=1` to avoid launching UI during tests.
pub fn open_system_permission_settings(permission_id: &str) -> Result<String> {
    let url = permission_settings_url(permission_id)?.ok_or_else(|| {
        AutomationError::Unsupported(format!("no settings url for permission '{permission_id}'"))
    })?;

    if std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1") {
        return Ok(url.to_string());
    }

    #[cfg(target_os = "macos")]
    {
        if permission_id == "screen_recording" {
            // Best-effort trigger so the app registers in System Settings -> Screen Recording.
            macos_request_screen_recording_permission();
        }
        let status = std::process::Command::new("open").arg(url).status()?;
        if !status.success() {
            return Err(AutomationError::ComputerUse(format!(
                "failed to open macOS System Settings ({url}): exit {status}"
            )));
        }
        Ok(url.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(AutomationError::Unsupported(format!(
            "opening system permission settings ({url}) is only supported on macOS"
        )))
    }
}

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

#[cfg(target_os = "macos")]
pub fn macos_is_accessibility_trusted() -> bool {
    // SAFETY: Pure C boolean query in ApplicationServices with no pointer arguments.
    unsafe { AXIsProcessTrusted() }
}

#[cfg(target_os = "macos")]
pub fn macos_has_screen_recording_permission() -> bool {
    // SAFETY: Pure C boolean query in CoreGraphics with no pointer arguments.
    unsafe { CGPreflightScreenCaptureAccess() }
}

#[cfg(target_os = "macos")]
pub fn macos_request_screen_recording_permission() -> bool {
    // SAFETY: Pure C boolean request in CoreGraphics with no pointer arguments.
    unsafe { CGRequestScreenCaptureAccess() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn carrier_detection_distinguishes_app_and_cli() {
        let helper_app = detect_carrier_from(
            &PathBuf::from(
                "/Users/test/.bifrost/helpers/Bifrost Computer Use.app/Contents/MacOS/BifrostComputerUse",
            ),
            Some("iTerm.app"),
        );
        assert_eq!(helper_app.kind, "desktop_app");
        assert_eq!(helper_app.display_name, "Bifrost Computer Use.app");
        assert!(helper_app.warning.is_none());

        let helper_bin = detect_carrier_from(&PathBuf::from("/tmp/BifrostComputerUse"), None);
        assert_eq!(helper_bin.kind, "desktop_app");
        assert_eq!(helper_bin.display_name, "Bifrost Computer Use.app");
        assert!(helper_bin.warning.is_none());

        let app = detect_carrier_from(
            &PathBuf::from("/Applications/Bifrost.app/Contents/MacOS/bifrost-desktop"),
            None,
        );
        assert_eq!(app.kind, "desktop_app");
        assert_eq!(app.display_name, "Bifrost.app");
        assert!(app.warning.is_none());

        let cli = detect_carrier_from(&PathBuf::from("/usr/local/bin/bifrost"), Some("iTerm.app"));
        assert_eq!(cli.kind, "cli_terminal");
        assert_eq!(cli.display_name, "iTerm.app");
        if cfg!(target_os = "macos") {
            assert!(cli
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("bifrost remote setup --install-helper")));
        }

        let cli_report = build_permissions_report(
            "macos",
            cli,
            PermissionState::Denied,
            PermissionState::Denied,
            PermissionState::Unknown,
        );
        assert!(cli_report.items[0]
            .guidance
            .contains("bifrost remote setup --install-helper"));
    }

    #[test]
    fn report_builder_computes_readiness_for_macos_and_other_platforms() {
        let carrier = detect_carrier_from(
            &PathBuf::from("/Applications/Bifrost.app/Contents/MacOS/bifrost"),
            None,
        );
        let ready = build_permissions_report(
            "macos",
            carrier.clone(),
            PermissionState::Granted,
            PermissionState::Granted,
            PermissionState::Unknown,
        );
        assert!(ready.computer_use_supported);
        assert!(ready.computer_use_ready);
        assert_eq!(ready.items.len(), 3);

        let missing = build_permissions_report(
            "macos",
            carrier.clone(),
            PermissionState::Denied,
            PermissionState::Granted,
            PermissionState::Unknown,
        );
        assert!(!missing.computer_use_ready);

        let linux = build_permissions_report(
            "linux",
            carrier,
            PermissionState::NotRequired,
            PermissionState::NotRequired,
            PermissionState::NotRequired,
        );
        assert!(!linux.computer_use_supported);
        assert!(!linux.computer_use_ready);
    }

    #[test]
    fn settings_url_and_dry_run_open_work() {
        assert!(permission_settings_url("accessibility").unwrap().is_some());
        assert!(permission_settings_url("screen_recording")
            .unwrap()
            .is_some());
        assert!(permission_settings_url("automation").unwrap().is_some());
        assert!(permission_settings_url("unknown").is_err());

        std::env::set_var("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
        let opened = open_system_permission_settings("accessibility").expect("dry run");
        assert!(opened.contains("Privacy_Accessibility"));
        std::env::remove_var("BIFROST_AUTOMATION_DRY_RUN_OPEN");

        let live_report = probe_permissions();
        assert!(!live_report.platform.is_empty());
    }
}
