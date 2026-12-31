#[cfg(target_os = "macos")]
use std::ffi::c_void;
use std::path::Path;

#[cfg(target_os = "macos")]
use core_foundation::base::TCFType;
#[cfg(target_os = "macos")]
use core_foundation::boolean::CFBoolean;
#[cfg(target_os = "macos")]
use core_foundation::dictionary::CFDictionary;
#[cfg(target_os = "macos")]
use core_foundation::string::CFString;
use serde::{Deserialize, Serialize};

use crate::config::{AutomationError, Result};

#[cfg(any(target_os = "macos", test))]
pub(crate) const SYSTEM_EVENTS_BUNDLE_ID: &str = "com.apple.systemevents";
#[cfg(any(target_os = "macos", test))]
pub(crate) const AE_NO_ERR: i32 = 0;
#[cfg(any(target_os = "macos", test))]
pub(crate) const AE_PROC_NOT_FOUND: i32 = -600;
#[cfg(any(target_os = "macos", test))]
pub(crate) const AE_ERR_EVENT_NOT_PERMITTED: i32 = -1743;
#[cfg(any(target_os = "macos", test))]
pub(crate) const AE_ERR_EVENT_WOULD_REQUIRE_USER_CONSENT: i32 = -1744;

#[cfg(target_os = "macos")]
const AE_TYPE_APPLICATION_BUNDLE_ID: u32 = u32::from_be_bytes(*b"bund");
#[cfg(target_os = "macos")]
const AE_TYPE_WILD_CARD: u32 = u32::from_be_bytes(*b"****");
#[cfg(target_os = "macos")]
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1;
#[cfg(target_os = "macos")]
const K_CG_NULL_WINDOW_ID: u32 = 0;
#[cfg(target_os = "macos")]
const K_CG_WINDOW_IMAGE_DEFAULT: u32 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PermissionConsentKind {
    Accessibility,
    ScreenRecording,
    Automation,
}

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

pub(crate) fn require_permission_settings_url(permission_id: &str) -> Result<&'static str> {
    match permission_id {
        "accessibility" => {
            Ok("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        }
        "screen_recording" => {
            Ok("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
        }
        "automation" => {
            Ok("x-apple.systempreferences:com.apple.preference.security?Privacy_Automation")
        }
        _ => Err(AutomationError::InvalidArgument(format!(
            "unknown permission id '{permission_id}' (expected accessibility, screen_recording, or automation)"
        ))),
    }
}

pub fn permission_settings_url(permission_id: &str) -> Result<Option<&'static str>> {
    require_permission_settings_url(permission_id).map(Some)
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
        let automation_guidance = match automation {
            PermissionState::Granted => format!(
                "Automation permission is granted for '{}' to control System Events.",
                carrier.display_name
            ),
            PermissionState::Denied => format!(
                "Enable '{}' in System Settings -> Privacy & Security -> Automation -> System Events.{helper_tip}",
                carrier.display_name
            ),
            _ => format!(
                "Click Authorize to request macOS Automation consent for '{}' and register it in System Settings -> Privacy & Security -> Automation.{helper_tip}",
                carrier.display_name
            ),
        };
        let items = vec![
            PermissionItem {
                id: "accessibility".to_string(),
                title: "Accessibility (辅助功能)".to_string(),
                state: accessibility,
                required_for:
                    "Reading app accessibility trees and dispatching mouse/keyboard actions"
                        .to_string(),
                settings_url: Some(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
                        .to_string(),
                ),
                guidance: if accessibility == PermissionState::Granted {
                    format!("Accessibility is granted to '{}'.", carrier.display_name)
                } else {
                    format!("Enable '{}' in System Settings -> Privacy & Security -> Accessibility.{helper_tip}", carrier.display_name)
                },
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
                guidance: if screen_recording == PermissionState::Granted {
                    format!(
                        "Screen & System Audio Recording is granted to '{}'.",
                        carrier.display_name
                    )
                } else {
                    format!("Enable '{}' in System Settings -> Privacy & Security -> Screen & System Audio Recording.{helper_tip}", carrier.display_name)
                },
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
                guidance: automation_guidance,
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

/// A macOS host never requests TCC for itself. Only the independently
/// launched helper probes its own process. Other platforms keep local status.
pub fn permissions_for_data_dir(data_dir: &Path) -> PermissionsReport {
    permissions_for_helper(crate::probe_platform_cua_helper(data_dir).as_ref())
}

pub(crate) fn permissions_for_helper(
    helper: Option<&crate::computer::CuaHelperStatus>,
) -> PermissionsReport {
    use crate::computer::helper_protocol::CUA_HELPER_EXECUTABLE_NAME;
    let Some(helper) = helper else {
        return probe_permissions();
    };
    let executable = Path::new(&helper.app_path)
        .join("Contents/MacOS")
        .join(CUA_HELPER_EXECUTABLE_NAME);
    let mut carrier = detect_carrier_from(&executable, None);
    if !helper.running {
        let action = if helper.installed && !helper.upgrade_required {
            "--launch-helper"
        } else {
            "--install-helper --launch-helper"
        };
        carrier.warning = Some(format!(
            "Run `bifrost remote setup {action} --open` to authorize Bifrost Computer Use.app."
        ));
    } else if helper.upgrade_required {
        let actual = helper
            .protocol_version
            .unwrap_or(crate::computer::CUA_HELPER_LEGACY_PROTOCOL_VERSION);
        carrier.warning = Some(format!(
            "Bifrost Computer Use.app helper protocol v{actual} is older than required v{}. Run `bifrost remote setup --install-helper --launch-helper --open` to upgrade (re-grant macOS permissions if prompted).",
            helper.required_protocol_version
        ));
    }
    let state = |granted| {
        if helper.running {
            permission_state_from_bool(granted)
        } else {
            PermissionState::Unknown
        }
    };
    let mut report = build_permissions_report(
        "macos",
        carrier,
        state(helper.accessibility_trusted),
        state(helper.screen_recording_granted),
        if helper.running {
            helper.automation_permission
        } else {
            PermissionState::Unknown
        },
    );
    if !helper.running {
        if let Some(warning) = &report.carrier.warning {
            for item in &mut report.items {
                item.guidance.clone_from(warning);
                item.settings_url = None;
            }
        }
    }
    report
}

pub(crate) fn permission_consent_kind(permission_id: &str) -> Option<PermissionConsentKind> {
    match permission_id {
        "accessibility" => Some(PermissionConsentKind::Accessibility),
        "screen_recording" => Some(PermissionConsentKind::ScreenRecording),
        "automation" => Some(PermissionConsentKind::Automation),
        _ => None,
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn ae_status_to_permission_state(status: i32) -> PermissionState {
    match status {
        AE_NO_ERR => PermissionState::Granted,
        AE_ERR_EVENT_NOT_PERMITTED => PermissionState::Denied,
        AE_ERR_EVENT_WOULD_REQUIRE_USER_CONSENT => PermissionState::Unknown,
        _ => PermissionState::Unknown,
    }
}

#[cfg(any(target_os = "macos", test))]
const AUTOMATION_CACHE_NONE: u8 = 0;
#[cfg(any(target_os = "macos", test))]
const AUTOMATION_CACHE_GRANTED: u8 = 1;
#[cfg(any(target_os = "macos", test))]
const AUTOMATION_CACHE_DENIED: u8 = 2;

#[cfg(target_os = "macos")]
static LAST_AUTOMATION_PERMISSION: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(AUTOMATION_CACHE_NONE);

#[cfg(any(target_os = "macos", test))]
const AUTOMATION_PROBE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(target_os = "macos")]
static LAST_AUTOMATION_PROBE_AT: parking_lot::Mutex<Option<(PermissionState, std::time::Instant)>> =
    parking_lot::Mutex::new(None);

#[cfg(any(target_os = "macos", test))]
pub(crate) fn probe_automation_permission_cached_with<FProbe, FLaunch, FSleep>(
    cache: &std::sync::atomic::AtomicU8,
    ask_user_if_needed: bool,
    mut probe: FProbe,
    mut launch_target: FLaunch,
    mut sleep_step: FSleep,
) -> PermissionState
where
    FProbe: FnMut(bool) -> i32,
    FLaunch: FnMut() -> bool,
    FSleep: FnMut(),
{
    use std::sync::atomic::Ordering;
    let status = probe(ask_user_if_needed);
    let final_status = if status == AE_PROC_NOT_FOUND && ask_user_if_needed {
        if !launch_target() {
            status
        } else {
            let mut retry_status = status;
            for _ in 0..10 {
                retry_status = probe(true);
                if retry_status != AE_PROC_NOT_FOUND {
                    break;
                }
                sleep_step();
            }
            retry_status
        }
    } else {
        status
    };

    let state = ae_status_to_permission_state(final_status);
    match state {
        PermissionState::Granted => {
            cache.store(AUTOMATION_CACHE_GRANTED, Ordering::Relaxed);
            PermissionState::Granted
        }
        PermissionState::Denied => {
            cache.store(AUTOMATION_CACHE_DENIED, Ordering::Relaxed);
            PermissionState::Denied
        }
        other => {
            // macOS auto-quits idle System Events.app after ~5 minutes, causing passive
            // `AEDeterminePermissionToAutomateTarget(..., ask=false)` to return procNotFound (-600).
            // Retain the last definitive state observed in this process instead of flapping.
            if final_status == AE_PROC_NOT_FOUND && !ask_user_if_needed {
                match cache.load(Ordering::Relaxed) {
                    AUTOMATION_CACHE_GRANTED => return PermissionState::Granted,
                    AUTOMATION_CACHE_DENIED => return PermissionState::Denied,
                    _ => {}
                }
            }
            other
        }
    }
}

#[cfg(test)]
pub(crate) fn probe_automation_permission_with<FProbe, FLaunch, FSleep>(
    ask_user_if_needed: bool,
    probe: FProbe,
    launch_target: FLaunch,
    sleep_step: FSleep,
) -> PermissionState
where
    FProbe: FnMut(bool) -> i32,
    FLaunch: FnMut() -> bool,
    FSleep: FnMut(),
{
    let local_cache = std::sync::atomic::AtomicU8::new(AUTOMATION_CACHE_NONE);
    probe_automation_permission_cached_with(
        &local_cache,
        ask_user_if_needed,
        probe,
        launch_target,
        sleep_step,
    )
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn launch_system_events_with<FRun>(mut run: FRun) -> bool
where
    FRun: FnMut(&str, &[&str]) -> bool,
{
    run("open", &["-g", "-b", SYSTEM_EVENTS_BUNDLE_ID])
        || run(
            "osascript",
            &[
                "-e",
                r#"tell application id "com.apple.systemevents" to return name"#,
            ],
        )
}

pub(crate) fn request_permission_consent_with<FRequest>(
    permission_id: &str,
    dry_run: bool,
    mut request_consent: FRequest,
) -> Result<PermissionConsentKind>
where
    FRequest: FnMut(PermissionConsentKind),
{
    let kind = permission_consent_kind(permission_id).ok_or_else(|| {
        AutomationError::InvalidArgument(format!(
            "unknown permission id '{permission_id}' (expected accessibility, screen_recording, or automation)"
        ))
    })?;
    if !dry_run {
        request_consent(kind);
    }
    Ok(kind)
}

pub(crate) fn open_system_permission_settings_with<FRequest, FOpen>(
    permission_id: &str,
    dry_run: bool,
    mut request_consent: FRequest,
    mut open_url: FOpen,
) -> Result<String>
where
    FRequest: FnMut(PermissionConsentKind),
    FOpen: FnMut(&str) -> Result<()>,
{
    let url = require_permission_settings_url(permission_id)?;

    if dry_run {
        return Ok(url.to_string());
    }

    if let Some(kind) = permission_consent_kind(permission_id) {
        request_consent(kind);
    }
    open_url(url)?;
    Ok(url.to_string())
}

pub(crate) fn permission_state_from_bool(granted: bool) -> PermissionState {
    if granted {
        PermissionState::Granted
    } else {
        PermissionState::Denied
    }
}

#[cfg(target_os = "macos")]
pub fn probe_permissions() -> PermissionsReport {
    let carrier = detect_carrier();
    build_permissions_report(
        "macos",
        carrier,
        permission_state_from_bool(macos_is_accessibility_trusted()),
        permission_state_from_bool(macos_has_screen_recording_permission()),
        macos_probe_automation_permission(false),
    )
}

#[cfg(not(target_os = "macos"))]
pub fn probe_permissions() -> PermissionsReport {
    let carrier = detect_carrier();
    build_permissions_report(
        std::env::consts::OS,
        carrier,
        PermissionState::NotRequired,
        PermissionState::NotRequired,
        PermissionState::NotRequired,
    )
}

/// Opens the OS privacy settings pane for `permission_id`.
/// Honors `BIFROST_AUTOMATION_DRY_RUN_OPEN=1` to avoid launching UI during tests.
#[cfg(target_os = "macos")]
pub fn open_system_permission_settings(permission_id: &str) -> Result<String> {
    let dry_run = std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1");
    open_system_permission_settings_with(
        permission_id,
        dry_run,
        request_macos_permission_consent,
        open_macos_settings_url,
    )
}

/// Opens the OS privacy settings pane for `permission_id`.
/// Honors `BIFROST_AUTOMATION_DRY_RUN_OPEN=1` to avoid launching UI during tests.
#[cfg(not(target_os = "macos"))]
pub fn open_system_permission_settings(permission_id: &str) -> Result<String> {
    let dry_run = std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1");
    open_system_permission_settings_with(
        permission_id,
        dry_run,
        |_| {},
        |url| {
            Err(AutomationError::Unsupported(format!(
                "opening system permission settings ({url}) is only supported on macOS"
            )))
        },
    )
}

/// Triggers the OS permission registration/consent prompt for `permission_id`
/// without opening System Settings. Honors `BIFROST_AUTOMATION_DRY_RUN_OPEN=1`.
#[cfg(target_os = "macos")]
pub fn request_system_permission_consent(permission_id: &str) -> Result<()> {
    let dry_run = std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1");
    request_permission_consent_with(permission_id, dry_run, request_macos_permission_consent)?;
    Ok(())
}

/// Triggers the OS permission registration/consent prompt for `permission_id`
/// without opening System Settings. Honors `BIFROST_AUTOMATION_DRY_RUN_OPEN=1`.
#[cfg(not(target_os = "macos"))]
pub fn request_system_permission_consent(permission_id: &str) -> Result<()> {
    let dry_run = std::env::var("BIFROST_AUTOMATION_DRY_RUN_OPEN").as_deref() == Ok("1");
    request_permission_consent_with(permission_id, dry_run, |_| {})?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn request_macos_permission_consent(kind: PermissionConsentKind) {
    let _ = match kind {
        PermissionConsentKind::Accessibility => macos_request_accessibility_permission(),
        PermissionConsentKind::ScreenRecording => {
            static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            request_screen_consent_once(&BUSY, macos_has_screen_recording_permission(), || {
                macos_request_screen_recording_permission();
            });
            return;
        }
        PermissionConsentKind::Automation => {
            macos_probe_automation_permission(true) == PermissionState::Granted
        }
    };
}

/// ScreenCaptureKit may wait on a user dialog for longer than the HTTP/RPC
/// timeout. Keep registration in this TCC process, off the settings-open path.
/// Coalesce repeat clicks while a prompt is outstanding.
#[cfg(any(target_os = "macos", test))]
fn request_screen_consent_once(
    busy: &'static std::sync::atomic::AtomicBool,
    already_granted: bool,
    request: impl FnOnce() + Send + 'static,
) -> Option<std::thread::JoinHandle<()>> {
    use std::sync::atomic::Ordering;
    if already_granted || busy.swap(true, Ordering::AcqRel) {
        return None;
    }
    Some(std::thread::spawn(move || {
        request();
        busy.store(false, Ordering::Release);
    }))
}

#[cfg(target_os = "macos")]
pub(crate) fn check_open_settings_status(
    url: &str,
    status: std::process::ExitStatus,
) -> Result<()> {
    if !status.success() {
        return Err(AutomationError::ComputerUse(format!(
            "failed to open macOS System Settings ({url}): exit {status}"
        )));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn open_macos_settings_url(url: &str) -> Result<()> {
    let status = std::process::Command::new("open").arg(url).status()?;
    check_open_settings_status(url, status)
}

#[cfg(target_os = "macos")]
pub(crate) fn run_quiet_command(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[cfg(target_os = "macos")]
#[repr(C, packed(2))]
struct AEDesc {
    descriptor_type: u32,
    data_handle: *mut c_void,
}

#[cfg(target_os = "macos")]
#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(
        options: core_foundation_sys::dictionary::CFDictionaryRef,
    ) -> u8;
    static kAXTrustedCheckOptionPrompt: core_foundation_sys::string::CFStringRef;
}

#[cfg(target_os = "macos")]
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGWindowListCreateImage(
        screen_bounds: CGRect,
        list_option: u32,
        window_id: u32,
        image_option: u32,
    ) -> *mut c_void;
    fn CGImageRelease(image: *mut c_void);
}

#[cfg(target_os = "macos")]
#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn AECreateDesc(
        type_code: u32,
        data_ptr: *const c_void,
        data_size: isize,
        result: *mut AEDesc,
    ) -> i32;
    fn AEDisposeDesc(the_ae_desc: *mut AEDesc) -> i32;
    fn AEDeterminePermissionToAutomateTarget(
        target: *const AEDesc,
        the_ae_event_class: u32,
        the_ae_event_id: u32,
        ask_user_if_needed: u8,
    ) -> i32;
}

#[cfg(target_os = "macos")]
pub fn macos_is_accessibility_trusted() -> bool {
    // SAFETY: Pure C boolean query in ApplicationServices with no pointer arguments.
    unsafe { AXIsProcessTrusted() }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_check_accessibility_permission_with_key(
    prompt_key: core_foundation_sys::string::CFStringRef,
    prompt: bool,
) -> bool {
    // SAFETY: `prompt_key` is either null (handled by fallback) or an immutable CFStringRef
    // (`kAXTrustedCheckOptionPrompt` exported by ApplicationServices); `CFDictionary` retains
    // key/value cleanly and releases on drop.
    unsafe {
        if prompt_key.is_null() {
            return AXIsProcessTrusted();
        }
        let key = CFString::wrap_under_get_rule(prompt_key);
        let options = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::from(prompt))]);
        AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) != 0
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_check_accessibility_permission(prompt: bool) -> bool {
    // SAFETY: Reading the immutable system symbol `kAXTrustedCheckOptionPrompt`.
    macos_check_accessibility_permission_with_key(unsafe { kAXTrustedCheckOptionPrompt }, prompt)
}

#[cfg(target_os = "macos")]
pub fn macos_request_accessibility_permission() -> bool {
    macos_check_accessibility_permission(true)
}

#[cfg(target_os = "macos")]
pub fn macos_has_screen_recording_permission() -> bool {
    // SAFETY: Pure C boolean query in CoreGraphics with no pointer arguments.
    unsafe { CGPreflightScreenCaptureAccess() }
}

#[cfg(target_os = "macos")]
pub fn macos_request_screen_recording_permission() -> bool {
    // SAFETY: Pure C boolean request in CoreGraphics with no pointer arguments.
    let granted = unsafe { CGRequestScreenCaptureAccess() };
    if !granted {
        let _ = macos_trigger_screen_recording_registration();
    }
    granted
}

/// Performs a lightweight 1x1 in-process screen capture call and immediately releases
/// the resulting `CGImageRef` so macOS 15/26 TCC creates the app entry under
/// System Settings -> Privacy & Security -> Screen & System Audio Recording.
#[cfg(target_os = "macos")]
pub(crate) fn macos_trigger_screen_recording_registration() -> bool {
    let rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: 1.0,
            height: 1.0,
        },
    };
    // SAFETY: `CGRect` is passed by value with constant CoreGraphics flags; any non-null
    // `CGImageRef` returned is immediately released via `CGImageRelease`.
    unsafe {
        let img = CGWindowListCreateImage(
            rect,
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
            K_CG_NULL_WINDOW_ID,
            K_CG_WINDOW_IMAGE_DEFAULT,
        );
        let ok = !img.is_null();
        if ok {
            CGImageRelease(img);
        }
        ok
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_ae_determine_permission_for_bundle(
    bundle_id: &str,
    ask_user_if_needed: bool,
) -> i32 {
    let mut desc = AEDesc {
        descriptor_type: 0,
        data_handle: std::ptr::null_mut(),
    };
    let bytes = bundle_id.as_bytes();
    // SAFETY: `bytes.as_ptr()` is valid for `bytes.len()` bytes during `AECreateDesc`;
    // `desc` is properly initialized and always disposed via `AEDisposeDesc` before returning.
    unsafe {
        let create_status = AECreateDesc(
            AE_TYPE_APPLICATION_BUNDLE_ID,
            bytes.as_ptr().cast::<c_void>(),
            bytes.len() as isize,
            &mut desc,
        );
        if create_status != AE_NO_ERR {
            return create_status;
        }
        let perm_status = AEDeterminePermissionToAutomateTarget(
            &desc,
            AE_TYPE_WILD_CARD,
            AE_TYPE_WILD_CARD,
            u8::from(ask_user_if_needed),
        );
        let _ = AEDisposeDesc(&mut desc);
        perm_status
    }
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn probe_automation_with_ttl<F>(
    ttl_cache: &parking_lot::Mutex<Option<(PermissionState, std::time::Instant)>>,
    ask_user_if_needed: bool,
    ttl: std::time::Duration,
    probe: F,
) -> PermissionState
where
    F: FnOnce() -> PermissionState,
{
    if !ask_user_if_needed {
        if let Some((cached, at)) = *ttl_cache.lock() {
            if matches!(cached, PermissionState::Granted | PermissionState::Denied)
                && at.elapsed() < ttl
            {
                return cached;
            }
        }
    }
    let state = probe();
    if matches!(state, PermissionState::Granted | PermissionState::Denied) {
        *ttl_cache.lock() = Some((state, std::time::Instant::now()));
    }
    state
}

#[cfg(target_os = "macos")]
pub fn macos_probe_automation_permission(ask_user_if_needed: bool) -> PermissionState {
    probe_automation_with_ttl(
        &LAST_AUTOMATION_PROBE_AT,
        ask_user_if_needed,
        AUTOMATION_PROBE_TTL,
        || {
            probe_automation_permission_cached_with(
                &LAST_AUTOMATION_PERMISSION,
                ask_user_if_needed,
                |ask| macos_ae_determine_permission_for_bundle(SYSTEM_EVENTS_BUNDLE_ID, ask),
                || launch_system_events_with(run_quiet_command),
                || std::thread::sleep(std::time::Duration::from_millis(100)),
            )
        },
    )
}

#[cfg(test)]
pub(crate) static DRY_RUN_OPEN_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn cached_automation_probe_prevents_flapping_when_system_events_idles_out() {
        let cache = std::sync::atomic::AtomicU8::new(AUTOMATION_CACHE_NONE);
        // First passive probe observes Granted while System Events is running.
        assert_eq!(
            probe_automation_permission_cached_with(&cache, false, |_| AE_NO_ERR, || false, || {}),
            PermissionState::Granted
        );
        // When System Events auto-quits, passive probe returns procNotFound (-600)
        // and must stay Granted rather than flapping to Unknown.
        assert_eq!(
            probe_automation_permission_cached_with(
                &cache,
                false,
                |_| AE_PROC_NOT_FOUND,
                || false,
                || {}
            ),
            PermissionState::Granted
        );
        // If permission is later explicitly revoked, cache updates to Denied.
        assert_eq!(
            probe_automation_permission_cached_with(
                &cache,
                false,
                |_| AE_ERR_EVENT_NOT_PERMITTED,
                || false,
                || {}
            ),
            PermissionState::Denied
        );
        assert_eq!(
            probe_automation_permission_cached_with(
                &cache,
                false,
                |_| AE_PROC_NOT_FOUND,
                || false,
                || {}
            ),
            PermissionState::Denied
        );
        let fresh = std::sync::atomic::AtomicU8::new(AUTOMATION_CACHE_NONE);
        assert_eq!(
            probe_automation_permission_cached_with(
                &fresh,
                true,
                |_| AE_PROC_NOT_FOUND,
                || false,
                || {}
            ),
            PermissionState::Unknown
        );
        let mut calls = 0;
        assert_eq!(
            probe_automation_permission_cached_with(
                &fresh,
                true,
                |_| {
                    calls += 1;
                    if calls < 3 {
                        AE_PROC_NOT_FOUND
                    } else {
                        AE_NO_ERR
                    }
                },
                || true,
                || {}
            ),
            PermissionState::Granted
        );
    }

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
        assert!(cli_report.items[2].guidance.contains("Click Authorize"));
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
            PermissionState::Granted,
        );
        assert!(ready.computer_use_supported);
        assert!(ready.computer_use_ready);
        assert_eq!(ready.items.len(), 3);
        assert_eq!(ready.items[2].state, PermissionState::Granted);
        assert!(ready.items[2].guidance.contains("is granted"));

        let missing = build_permissions_report(
            "macos",
            carrier.clone(),
            PermissionState::Denied,
            PermissionState::Granted,
            PermissionState::Denied,
        );
        assert!(!missing.computer_use_ready);
        assert_eq!(missing.items[2].state, PermissionState::Denied);
        assert!(missing.items[2]
            .guidance
            .contains("Privacy & Security -> Automation"));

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
    fn helper_is_the_only_macos_permission_carrier() {
        use PermissionState::{Denied, Granted, Unknown};
        let mut helper = crate::computer::CuaHelperStatus {
            installed: true,
            signed: true,
            running: true,
            pid: Some(42),
            bundle_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            protocol_version: Some(crate::computer::CUA_HELPER_PROTOCOL_VERSION),
            required_protocol_version: crate::computer::CUA_HELPER_PROTOCOL_VERSION,
            upgrade_required: false,
            app_path: "Bifrost Computer Use.app".into(),
            bundle_id: "com.bifrost.computer-use".into(),
            accessibility_trusted: true,
            screen_recording_granted: true,
            automation_permission: Granted,
            overlay_available: true,
            screencapturekit_available: true,
            frontmost_app: None,
        };
        let ready = permissions_for_helper(Some(&helper));
        assert!(ready.computer_use_ready);
        assert_eq!(ready.carrier.display_name, "Bifrost Computer Use.app");
        assert!(ready
            .items
            .iter()
            .all(|i| i.state == Granted && i.guidance.contains(&ready.carrier.display_name)));
        for (ax, sr) in [(false, true), (true, false), (false, false)] {
            helper.accessibility_trusted = ax;
            helper.screen_recording_granted = sr;
            let partial = permissions_for_helper(Some(&helper));
            assert!(!partial.computer_use_ready);
            assert_eq!(partial.items[0].state, if ax { Granted } else { Denied });
            assert_eq!(partial.items[1].state, if sr { Granted } else { Denied });
        }
        helper.accessibility_trusted = true;
        helper.screen_recording_granted = true;
        helper.running = false;
        for installed in [true, false] {
            helper.installed = installed;
            let stopped = permissions_for_helper(Some(&helper));
            assert!(!stopped.computer_use_ready);
            assert!(stopped
                .items
                .iter()
                .all(|i| i.state == Unknown && i.settings_url.is_none()));
            let hint = stopped.carrier.warning.unwrap();
            assert_eq!(hint.contains("--install-helper"), !installed);
            assert!(hint.contains("--launch-helper"));
        }
        helper.running = true;
        helper.installed = true;
        helper.protocol_version = Some(crate::computer::CUA_HELPER_LEGACY_PROTOCOL_VERSION);
        helper.upgrade_required = true;
        let outdated = permissions_for_helper(Some(&helper));
        assert!(outdated.computer_use_ready);
        let warning = outdated
            .carrier
            .warning
            .expect("outdated protocol must emit upgrade warning");
        assert!(warning.contains("protocol v1"));
        assert!(warning.contains("--install-helper --launch-helper --open"));
    }

    #[test]
    fn ae_status_mapping_and_automation_probe_retries_cover_all_branches() {
        assert_eq!(permission_state_from_bool(true), PermissionState::Granted);
        assert_eq!(permission_state_from_bool(false), PermissionState::Denied);
        assert_eq!(
            ae_status_to_permission_state(AE_NO_ERR),
            PermissionState::Granted
        );
        assert_eq!(
            ae_status_to_permission_state(AE_ERR_EVENT_NOT_PERMITTED),
            PermissionState::Denied
        );
        assert_eq!(
            ae_status_to_permission_state(AE_ERR_EVENT_WOULD_REQUIRE_USER_CONSENT),
            PermissionState::Unknown
        );
        assert_eq!(
            ae_status_to_permission_state(AE_PROC_NOT_FOUND),
            PermissionState::Unknown
        );
        assert_eq!(ae_status_to_permission_state(-1), PermissionState::Unknown);

        // ask_user_if_needed=false on procNotFound must return Unknown without launching or sleeping.
        let mut launched = false;
        let mut sleeps = 0usize;
        let passive = probe_automation_permission_with(
            false,
            |ask| {
                assert!(!ask);
                AE_PROC_NOT_FOUND
            },
            || {
                launched = true;
                true
            },
            || sleeps += 1,
        );
        assert_eq!(passive, PermissionState::Unknown);
        assert!(!launched);
        assert_eq!(sleeps, 0);

        // Direct Granted / Denied / NeedsConsent without launching target.
        assert_eq!(
            probe_automation_permission_with(false, |_| AE_NO_ERR, || unreachable!(), || {}),
            PermissionState::Granted
        );
        assert_eq!(
            probe_automation_permission_with(
                true,
                |_| AE_ERR_EVENT_NOT_PERMITTED,
                || unreachable!(),
                || {}
            ),
            PermissionState::Denied
        );
        assert_eq!(
            probe_automation_permission_with(
                false,
                |_| AE_ERR_EVENT_WOULD_REQUIRE_USER_CONSENT,
                || unreachable!(),
                || {}
            ),
            PermissionState::Unknown
        );

        // ask_user_if_needed=true on procNotFound launches System Events and retries until settled.
        let mut calls = 0usize;
        let mut launch_calls = 0usize;
        let mut retry_sleeps = 0usize;
        let recovered = probe_automation_permission_with(
            true,
            |ask| {
                assert!(ask);
                calls += 1;
                if calls <= 3 {
                    AE_PROC_NOT_FOUND
                } else {
                    AE_NO_ERR
                }
            },
            || {
                launch_calls += 1;
                true
            },
            || retry_sleeps += 1,
        );
        assert_eq!(recovered, PermissionState::Granted);
        assert_eq!(launch_calls, 1);
        assert_eq!(calls, 4);
        assert_eq!(retry_sleeps, 2);

        // Launch failure returns Unknown immediately without retries.
        let mut fail_probes = 0usize;
        let launch_failed = probe_automation_permission_with(
            true,
            |_| {
                fail_probes += 1;
                AE_PROC_NOT_FOUND
            },
            || false,
            || unreachable!(),
        );
        assert_eq!(launch_failed, PermissionState::Unknown);
        assert_eq!(fail_probes, 1);

        // Persistent procNotFound terminates after bounded retries.
        let mut bounded_sleeps = 0usize;
        let still_missing = probe_automation_permission_with(
            true,
            |_| AE_PROC_NOT_FOUND,
            || true,
            || bounded_sleeps += 1,
        );
        assert_eq!(still_missing, PermissionState::Unknown);
        assert_eq!(bounded_sleeps, 10);
    }

    #[test]
    fn system_events_launch_fallback_and_open_permission_order_work() {
        let mut seen_cmds: Vec<String> = Vec::new();
        assert!(launch_system_events_with(|prog, args| {
            seen_cmds.push(format!("{prog} {}", args.join(" ")));
            prog == "open"
        }));
        assert_eq!(seen_cmds, vec!["open -g -b com.apple.systemevents"]);

        seen_cmds.clear();
        assert!(launch_system_events_with(|prog, args| {
            seen_cmds.push(format!("{prog} {}", args.join(" ")));
            prog == "osascript"
        }));
        assert_eq!(seen_cmds.len(), 2);
        assert!(seen_cmds[1].starts_with("osascript -e"));

        assert!(!launch_system_events_with(|_, _| false));

        assert_eq!(
            permission_consent_kind("accessibility"),
            Some(PermissionConsentKind::Accessibility)
        );
        assert_eq!(
            permission_consent_kind("screen_recording"),
            Some(PermissionConsentKind::ScreenRecording)
        );
        assert_eq!(
            permission_consent_kind("automation"),
            Some(PermissionConsentKind::Automation)
        );
        assert_eq!(permission_consent_kind("other"), None);

        // Dry run skips both consent and open_url.
        let dry_url = open_system_permission_settings_with(
            "automation",
            true,
            |_| unreachable!(),
            |_| unreachable!(),
        )
        .expect("dry run");
        assert!(dry_url.contains("Privacy_Automation"));

        // Live flow invokes consent BEFORE opening System Settings for each permission ID.
        for (id, expected_kind, expected_fragment) in [
            (
                "accessibility",
                PermissionConsentKind::Accessibility,
                "Privacy_Accessibility",
            ),
            (
                "screen_recording",
                PermissionConsentKind::ScreenRecording,
                "Privacy_ScreenCapture",
            ),
            (
                "automation",
                PermissionConsentKind::Automation,
                "Privacy_Automation",
            ),
        ] {
            let events = std::cell::RefCell::new(Vec::<String>::new());
            let opened = open_system_permission_settings_with(
                id,
                false,
                |kind| {
                    assert_eq!(kind, expected_kind);
                    events.borrow_mut().push("consent".to_string());
                },
                |url| {
                    assert!(url.contains(expected_fragment));
                    events.borrow_mut().push("open".to_string());
                    Ok(())
                },
            )
            .expect("open settings");
            assert!(opened.contains(expected_fragment));
            assert_eq!(*events.borrow(), vec!["consent", "open"]);
        }

        // Open URL error propagates cleanly.
        let err = open_system_permission_settings_with(
            "automation",
            false,
            |_| {},
            |_| Err(AutomationError::ComputerUse("open failed".into())),
        );
        assert!(matches!(err, Err(AutomationError::ComputerUse(_))));

        // Invalid permission ID returns InvalidArgument.
        assert!(matches!(
            open_system_permission_settings_with("unknown", false, |_| {}, |_| Ok(())),
            Err(AutomationError::InvalidArgument(_))
        ));

        // Standalone consent request helper honors dry_run and invokes consent for all 3 IDs.
        assert_eq!(
            request_permission_consent_with("screen_recording", true, |_| unreachable!()).unwrap(),
            PermissionConsentKind::ScreenRecording
        );
        let mut requested_kinds = Vec::new();
        for id in ["accessibility", "screen_recording", "automation"] {
            let kind =
                request_permission_consent_with(id, false, |k| requested_kinds.push(k)).unwrap();
            assert_eq!(Some(kind), permission_consent_kind(id));
        }
        assert_eq!(
            requested_kinds,
            vec![
                PermissionConsentKind::Accessibility,
                PermissionConsentKind::ScreenRecording,
                PermissionConsentKind::Automation,
            ]
        );
        assert!(matches!(
            request_permission_consent_with("unknown", false, |_| {}),
            Err(AutomationError::InvalidArgument(_))
        ));
    }

    #[test]
    fn recording_request_does_not_block_settings_or_duplicate_a_prompt() {
        use std::sync::atomic::AtomicBool;
        static BUSY: AtomicBool = AtomicBool::new(false);
        assert!(request_screen_consent_once(&BUSY, true, || panic!("already granted")).is_none());
        let (tx, rx) = std::sync::mpsc::channel();
        let first = request_screen_consent_once(&BUSY, false, move || {
            rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        })
        .unwrap();
        assert!(request_screen_consent_once(&BUSY, false, || panic!("duplicate")).is_none());
        tx.send(()).unwrap();
        first.join().unwrap();
        request_screen_consent_once(&BUSY, false, || {})
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn settings_url_and_dry_run_open_work() {
        let _lock = DRY_RUN_OPEN_LOCK.lock();
        assert!(permission_settings_url("accessibility").unwrap().is_some());
        assert!(permission_settings_url("screen_recording")
            .unwrap()
            .is_some());
        assert!(permission_settings_url("automation").unwrap().is_some());
        assert!(permission_settings_url("unknown").is_err());

        std::env::set_var("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
        let opened = open_system_permission_settings("accessibility").expect("dry run");
        assert!(opened.contains("Privacy_Accessibility"));
        let auto_opened = open_system_permission_settings("automation").expect("dry run auto");
        assert!(auto_opened.contains("Privacy_Automation"));
        request_system_permission_consent("screen_recording").expect("dry run consent");
        assert!(request_system_permission_consent("unknown").is_err());
        std::env::remove_var("BIFROST_AUTOMATION_DRY_RUN_OPEN");

        let live_report = probe_permissions();
        assert!(!live_report.platform.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_ffi_bindings_match_abi_and_probe_safely_without_prompting() {
        assert_eq!(std::mem::size_of::<AEDesc>(), 12);
        assert_eq!(std::mem::offset_of!(AEDesc, descriptor_type), 0);
        assert_eq!(std::mem::offset_of!(AEDesc, data_handle), 4);
        assert_eq!(std::mem::size_of::<CGRect>(), 32);

        if macos_has_screen_recording_permission() {
            request_macos_permission_consent(PermissionConsentKind::ScreenRecording);
            assert!(macos_trigger_screen_recording_registration());
            assert!(macos_request_screen_recording_permission());
        }

        // Non-prompting AXIsProcessTrustedWithOptions (and null-key fallback) must agree with AXIsProcessTrusted.
        assert_eq!(
            macos_check_accessibility_permission(false),
            macos_is_accessibility_trusted()
        );
        assert_eq!(
            macos_check_accessibility_permission_with_key(std::ptr::null(), false),
            macos_is_accessibility_trusted()
        );

        // Non-existent target bundle returns procNotFound without prompting.
        assert_eq!(
            macos_ae_determine_permission_for_bundle("com.bifrost.nonexistent.test.target", false),
            AE_PROC_NOT_FOUND
        );

        // Passive automation probe must never block or panic.
        let state = macos_probe_automation_permission(false);
        assert!(matches!(
            state,
            PermissionState::Granted | PermissionState::Denied | PermissionState::Unknown
        ));

        assert!(run_quiet_command("true", &[]));
        assert!(!run_quiet_command("false", &[]));

        let ok_status = std::process::Command::new("true").status().unwrap();
        assert!(check_open_settings_status("x-apple://ok", ok_status).is_ok());
        let bad_status = std::process::Command::new("false").status().unwrap();
        assert!(matches!(
            check_open_settings_status("x-apple://bad", bad_status),
            Err(AutomationError::ComputerUse(_))
        ));
    }

    #[test]
    fn probe_automation_with_ttl_caches_definitive_passive_states_and_bypasses_when_interactive() {
        let ttl_cache = parking_lot::Mutex::new(None);
        let calls = std::sync::atomic::AtomicUsize::new(0);

        // Unknown is never cached so subsequent passive probe retries live.
        let s0 =
            probe_automation_with_ttl(&ttl_cache, false, std::time::Duration::from_secs(5), || {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                PermissionState::Unknown
            });
        assert_eq!(s0, PermissionState::Unknown);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Granted is cached for passive probes within TTL.
        let s1 =
            probe_automation_with_ttl(&ttl_cache, false, std::time::Duration::from_secs(5), || {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                PermissionState::Granted
            });
        assert_eq!(s1, PermissionState::Granted);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);

        let s2 =
            probe_automation_with_ttl(&ttl_cache, false, std::time::Duration::from_secs(5), || {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                PermissionState::Denied
            });
        assert_eq!(s2, PermissionState::Granted);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);

        // Interactive probe (ask_user_if_needed=true) always bypasses cache and updates it.
        let s3 =
            probe_automation_with_ttl(&ttl_cache, true, std::time::Duration::from_secs(5), || {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                PermissionState::Denied
            });
        assert_eq!(s3, PermissionState::Denied);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);

        // Zero TTL forces live refresh on passive probe.
        let s4 = probe_automation_with_ttl(&ttl_cache, false, std::time::Duration::ZERO, || {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            PermissionState::Granted
        });
        assert_eq!(s4, PermissionState::Granted);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
    }
}
