//! macOS private/incognito browser window detection beyond window title strings.
//!
//! After navigating to a concrete page (such as `about:blank` or a normal website),
//! Chromium / Edge / Safari / Firefox windows on macOS often expose only the page title in
//! `CGWindowName` without `"Incognito"` / `"InPrivate"` / `"无痕"`. This module supplements
//! title matching with:
//! 1. Browser process argv inspection (`sysctl KERN_PROCARGS2`) for private-mode launch flags
//!    (`--incognito`, `--inprivate`, `-private-window`, `--private-window`, `--private`).
//! 2. Bounded Accessibility (`AXWindow`) chrome inspection that skips `AXWebArea` and
//!    `AXTabGroup`/`AXTabButton` subtrees so normal webpage text and tab titles never trigger
//!    false positives, while browser-native incognito/InPrivate/Private toolbar controls do.

use std::collections::{HashMap, VecDeque};

use crate::computer::WindowSummary;
use crate::policy::{is_browser_app, is_private_browser_window_title};

/// Parses a macOS `sysctl` `KERN_PROCARGS2` byte buffer into `argv` strings.
pub fn parse_macos_procargs2(buf: &[u8]) -> Vec<String> {
    if buf.len() < 4 {
        return Vec::new();
    }
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if argc <= 0 {
        return Vec::new();
    }
    let argc = (argc as usize).min(4096);
    let mut pos = 4usize;

    while pos < buf.len() && buf[pos] != 0 {
        pos += 1;
    }
    while pos < buf.len() && buf[pos] == 0 {
        pos += 1;
    }

    let mut argv = Vec::with_capacity(argc.min(64));
    for _ in 0..argc {
        if pos >= buf.len() {
            break;
        }
        let start = pos;
        while pos < buf.len() && buf[pos] != 0 {
            pos += 1;
        }
        argv.push(String::from_utf8_lossy(&buf[start..pos]).into_owned());
        if pos < buf.len() {
            pos += 1;
        }
    }
    argv
}

/// Returns `true` when browser process command-line arguments explicitly launch the process
/// in private/incognito browsing mode. Stops scanning after `--` so positional URLs never match.
pub fn argv_indicates_private_browser_mode(argv: &[String]) -> bool {
    if argv.len() <= 1 {
        return false;
    }
    for arg in &argv[1..] {
        let trimmed = arg.trim();
        if trimmed == "--" {
            break;
        }
        if matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "--incognito"
                | "-incognito"
                | "--inprivate"
                | "-inprivate"
                | "-private-window"
                | "--private-window"
                | "--private"
                | "-private"
        ) {
            return true;
        }
    }
    false
}

/// Returns `true` for Accessibility subtrees that contain user webpage content or tab titles
/// and must be skipped during private-mode browser chrome inspection to avoid false positives.
pub fn should_skip_ax_privacy_subtree(role: &str, subrole: Option<&str>) -> bool {
    role.eq_ignore_ascii_case("AXWebArea")
        || role.eq_ignore_ascii_case("AXTabGroup")
        || subrole.is_some_and(|s| s.eq_ignore_ascii_case("AXTabButton"))
}

/// Returns `true` when a browser window chrome Accessibility label identifies an active
/// private/incognito/InPrivate window (e.g. Chrome's `Incognito` / `无痕` profile button,
/// Edge's `InPrivate` button, or Safari's `Private` toolbar indicator).
pub fn is_private_browser_chrome_label(role: &str, label: &str) -> bool {
    if !matches!(
        role,
        "AXWindow"
            | "AXToolbar"
            | "AXButton"
            | "AXMenuButton"
            | "AXPopUpButton"
            | "AXStaticText"
            | "AXImage"
    ) {
        return false;
    }
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_private_browser_window_title(trimmed) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        role,
        "AXButton" | "AXMenuButton" | "AXPopUpButton" | "AXStaticText"
    ) && (lower == "private"
        || lower.starts_with("private (")
        || lower.starts_with("private ·")
        || trimmed == "隐私"
        || trimmed == "隱私"
        || trimmed == "私密")
}

/// Evaluates a single browser window chrome Accessibility element for private-mode indicators.
pub fn ax_chrome_node_indicates_private_browser(
    role: &str,
    subrole: Option<&str>,
    title: Option<&str>,
    description: Option<&str>,
    help: Option<&str>,
    value: Option<&str>,
) -> bool {
    if should_skip_ax_privacy_subtree(role, subrole) {
        return false;
    }
    [title, description, help, value]
        .into_iter()
        .flatten()
        .any(|text| is_private_browser_chrome_label(role, text))
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AxPrivacyNodeAttrs {
    pub role: String,
    pub subrole: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub help: Option<String>,
    pub value: Option<String>,
}

const MAX_AX_PRIVACY_VISITED: usize = 160;
const MAX_AX_PRIVACY_DEPTH: usize = 6;

/// Bounded BFS over a browser window Accessibility chrome tree, skipping webpage and tab
/// subtrees (`AXWebArea`, `AXTabGroup`, `AXTabButton`) to avoid false positives.
pub(crate) fn ax_window_tree_indicates_private_browser<Node, FAttrs, FChildren>(
    root: Node,
    mut attrs_of: FAttrs,
    mut children_of: FChildren,
) -> bool
where
    FAttrs: FnMut(&Node, usize) -> AxPrivacyNodeAttrs,
    FChildren: FnMut(&Node) -> Vec<Node>,
{
    let mut queue: VecDeque<(Node, usize)> = VecDeque::from([(root, 0)]);
    let mut visited = 0usize;
    while let Some((elem, depth)) = queue.pop_front() {
        if visited >= MAX_AX_PRIVACY_VISITED {
            break;
        }
        visited += 1;
        let attrs = attrs_of(&elem, depth);
        if depth > 0 && should_skip_ax_privacy_subtree(&attrs.role, attrs.subrole.as_deref()) {
            continue;
        }
        let effective_role = if attrs.role.is_empty() && depth == 0 {
            "AXWindow"
        } else {
            &attrs.role
        };
        if ax_chrome_node_indicates_private_browser(
            effective_role,
            attrs.subrole.as_deref(),
            attrs.title.as_deref(),
            attrs.description.as_deref(),
            attrs.help.as_deref(),
            (depth > 0).then_some(attrs.value.as_deref()).flatten(),
        ) {
            return true;
        }
        if depth < MAX_AX_PRIVACY_DEPTH {
            for child in children_of(&elem) {
                queue.push_back((child, depth + 1));
            }
        }
    }
    false
}

/// Enriches browser `WindowSummary` entries with `is_private_browser = Some(true)` using
/// window titles, cached per-PID process argv inspection, and per-PID Accessibility chrome probes.
pub(crate) fn detect_private_browser_windows_with_probes<FPid, FAx>(
    windows: &mut [WindowSummary],
    mut pid_probe: FPid,
    mut ax_pid_probe: FAx,
) where
    FPid: FnMut(u32) -> bool,
    FAx: FnMut(u32, &[u64]) -> (HashMap<u64, bool>, Vec<String>),
{
    let mut pid_cache: HashMap<u32, bool> = HashMap::new();
    let mut pending_by_pid: HashMap<u32, Vec<usize>> = HashMap::new();

    for (idx, w) in windows.iter_mut().enumerate() {
        if !is_browser_app(Some(&w.app), w.bundle_id.as_deref()) {
            continue;
        }
        if w.is_private_browser == Some(true) || is_private_browser_window_title(&w.title) {
            w.is_private_browser = Some(true);
            continue;
        }
        let pid_is_private = *pid_cache.entry(w.pid).or_insert_with(|| pid_probe(w.pid));
        if pid_is_private {
            w.is_private_browser = Some(true);
            continue;
        }
        pending_by_pid.entry(w.pid).or_default().push(idx);
    }

    for (pid, indices) in pending_by_pid {
        let wids: Vec<u64> = indices.iter().map(|&i| windows[i].id).collect();
        let (private_wids, private_titles) = ax_pid_probe(pid, &wids);
        for idx in indices {
            let w = &mut windows[idx];
            if private_wids.get(&w.id).copied().unwrap_or(false)
                || (!w.title.is_empty() && private_titles.iter().any(|t| t == &w.title))
            {
                w.is_private_browser = Some(true);
            }
        }
    }
}

#[cfg(target_os = "macos")]
const CTL_KERN: i32 = 1;
#[cfg(target_os = "macos")]
const KERN_PROCARGS2: i32 = 49;

#[cfg(target_os = "macos")]
extern "C" {
    fn sysctl(
        name: *const i32,
        namelen: u32,
        oldp: *mut std::ffi::c_void,
        oldlenp: *mut usize,
        newp: *const std::ffi::c_void,
        newlen: usize,
    ) -> i32;
}

#[cfg(target_os = "macos")]
pub(crate) fn read_macos_pid_argv(pid: u32) -> Option<Vec<String>> {
    if pid == 0 {
        return None;
    }
    let mib = [CTL_KERN, KERN_PROCARGS2, pid as i32];
    let mut size: usize = 0;
    // SAFETY: Standard Darwin sysctl size probe for KERN_PROCARGS2.
    if unsafe {
        sysctl(
            mib.as_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null(),
            0,
        )
    } != 0
        || size == 0
    {
        return None;
    }
    let mut buf = vec![0u8; size.min(1024 * 1024)];
    let mut out_size = buf.len();
    // SAFETY: Reading KERN_PROCARGS2 bytes into caller-owned buffer.
    if unsafe {
        sysctl(
            mib.as_ptr(),
            3,
            buf.as_mut_ptr().cast(),
            &mut out_size,
            std::ptr::null(),
            0,
        )
    } != 0
        || out_size == 0
    {
        return None;
    }
    buf.truncate(out_size);
    let argv = parse_macos_procargs2(&buf);
    (!argv.is_empty()).then_some(argv)
}

#[cfg(target_os = "macos")]
pub(crate) fn is_private_browser_pid(pid: u32) -> bool {
    read_macos_pid_argv(pid).is_some_and(|argv| argv_indicates_private_browser_mode(&argv))
}

#[cfg(target_os = "macos")]
fn probe_macos_browser_ax_windows(
    pid: u32,
    target_wids: &[u64],
) -> (HashMap<u64, bool>, Vec<String>) {
    use core_foundation::array::CFArray;
    use core_foundation::base::{CFRelease, CFType, TCFType};

    use crate::computer::macos::{
        _AXUIElementGetWindow, ax_copy_attr, ax_string_attr, AXUIElementCreateApplication,
        AXUIElementRef,
    };
    use crate::permissions::macos_is_accessibility_trusted;

    let mut private_wids = HashMap::new();
    let mut private_titles = Vec::new();
    if !macos_is_accessibility_trusted() || pid == 0 {
        return (private_wids, private_titles);
    }
    // SAFETY: Owned AXUIElementRef released before returning.
    let app_ref = unsafe { AXUIElementCreateApplication(pid as i32) };
    if app_ref.is_null() {
        return (private_wids, private_titles);
    }
    if let Some(ax_windows_raw) = ax_copy_attr(app_ref, "AXWindows") {
        let ax_windows: CFArray<CFType> =
            unsafe { CFArray::wrap_under_create_rule(ax_windows_raw.cast()) };
        for win in ax_windows.iter() {
            let win_ref = win.as_CFTypeRef() as AXUIElementRef;
            let mut wnum: u32 = 0;
            let wid = (unsafe { _AXUIElementGetWindow(win_ref, &mut wnum) } == 0 && wnum != 0)
                .then_some(u64::from(wnum));
            if wid.is_some_and(|id| !target_wids.contains(&id)) {
                continue;
            }
            let found = ax_window_tree_indicates_private_browser(
                (*win).clone(),
                |node, depth| {
                    let elem = node.as_CFTypeRef() as AXUIElementRef;
                    AxPrivacyNodeAttrs {
                        role: ax_string_attr(elem, "AXRole").unwrap_or_default(),
                        subrole: ax_string_attr(elem, "AXSubrole"),
                        title: ax_string_attr(elem, "AXTitle"),
                        description: ax_string_attr(elem, "AXDescription"),
                        help: ax_string_attr(elem, "AXHelp"),
                        value: (depth > 0)
                            .then(|| ax_string_attr(elem, "AXValue"))
                            .flatten(),
                    }
                },
                |node| {
                    let elem = node.as_CFTypeRef() as AXUIElementRef;
                    ax_copy_attr(elem, "AXChildren")
                        .map(|raw| {
                            let arr: CFArray<CFType> =
                                unsafe { CFArray::wrap_under_create_rule(raw.cast()) };
                            arr.iter().map(|c| (*c).clone()).collect()
                        })
                        .unwrap_or_default()
                },
            );
            if let Some(id) = wid {
                private_wids.insert(id, found);
            } else if found {
                if let Some(t) = ax_string_attr(win_ref, "AXTitle") {
                    private_titles.push(t);
                }
            }
        }
    }
    unsafe { CFRelease(app_ref.cast()) };
    (private_wids, private_titles)
}

#[cfg(target_os = "macos")]
pub(crate) fn detect_macos_private_browser_windows(windows: &mut [WindowSummary]) {
    detect_private_browser_windows_with_probes(
        windows,
        is_private_browser_pid,
        probe_macos_browser_ax_windows,
    );
}
