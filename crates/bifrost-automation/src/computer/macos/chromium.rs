//! Background Chromium windows acknowledge posted keys even when the renderer
//! drops them. Replace the focused plain text selection through AX instead.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaretRestore {
    Restored,
    Unsupported,
    Failed,
}

fn classify_caret_restore_rc(rc: i32) -> CaretRestore {
    match rc {
        0 => CaretRestore::Restored,
        -25205 | -25208 => CaretRestore::Unsupported,
        _ => CaretRestore::Failed,
    }
}

fn failure(message: &str) -> AutomationError {
    AutomationError::ComputerUse(message.to_owned())
}

fn application(pid: i32, window: u32) -> Result<OwnedAxRef> {
    // SAFETY: Both Create and Copy return owned references, released by Drop.
    let app = OwnedAxRef(unsafe { AXUIElementCreateApplication(pid) });
    if !app.0.is_null() {
        // Ensure Electron and Chromium renderers expose their AX tree before querying focus.
        let _ = enable_ax_accessibility_for_app(app.0);
        if let Some(raw) = ax_copy_attr(app.0, "AXFocusedWindow") {
            let focused = OwnedAxRef(raw as AXUIElementRef);
            let mut id = 0;
            // SAFETY: AXFocusedWindow is retained until after the lookup.
            if unsafe { _AXUIElementGetWindow(focused.0, &mut id) } == 0 && id == window {
                return Ok(app);
            }
        }
    }
    Err(failure(
        "The target browser window changed. Refresh its state before typing.",
    ))
}

/// Returns `Ok(true)` when the exact target browser window is already focused inside the
/// frontmost application (so native keystrokes can be delivered directly without AXValue).
pub(super) fn is_foreground_window(pid: i32, window: u32) -> Result<bool> {
    let app = application(pid, window)?;
    Ok(ax_bool_attr(app.0, "AXFrontmost") == Some(true))
}

pub(super) fn ensure_foreground(pid: i32, window: u32) -> Result<()> {
    // NSWorkspace can cache the previous frontmost app between run-loop
    // iterations. Ask the exact AX application before sending any keys.
    let app = application(pid, window)?;
    let active = || ax_bool_attr(app.0, "AXFrontmost") == Some(true);
    if !active() {
        macos_objc::activate_running_application_by_pid(pid as u32);
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(20));
            if active() {
                break;
            }
        }
    }
    if !active() {
        return Err(failure("Browser activation failed. No keys sent."));
    }
    application(pid, window).map(|_| ())
}

fn splice(value: &str, range: CFRangeC, text: &str) -> Option<(String, CFRangeC)> {
    let start = usize::try_from(range.location).ok()?;
    let end = start.checked_add(usize::try_from(range.length).ok()?)?;
    let units: Vec<_> = value.encode_utf16().collect();
    // Reject stale offsets and ranges that split a UTF-16 surrogate pair.
    let mut next = String::from_utf16(units.get(..start)?).ok()?;
    next.push_str(text);
    next.push_str(&String::from_utf16(units.get(end..)?).ok()?);
    let location = range
        .location
        .checked_add(text.encode_utf16().count() as isize)?;
    Some((
        next,
        CFRangeC {
            location,
            length: 0,
        },
    ))
}

/// Deep Electron/Chromium renderers (e.g. VS Code / Electron 43 Monaco editor at depth 31)
/// require a depth ceiling well beyond 24 when searching for a background focused text field.
const FOCUSED_FIELD_MAX_DEPTH: usize = 40;
const FOCUSED_FIELD_MAX_VISITED: usize = 2500;

fn parse_cf_string_array(cf: &CFType) -> Vec<String> {
    let raw = cf.as_CFTypeRef();
    if raw.is_null() {
        return Vec::new();
    }
    // SAFETY: Verifies CoreFoundation type ID is CFArray before wrapping under Get rule.
    unsafe {
        if core_foundation_sys::base::CFGetTypeID(raw)
            != core_foundation_sys::array::CFArrayGetTypeID()
        {
            return Vec::new();
        }
        let arr: CFArray<CFType> = CFArray::wrap_under_get_rule(raw.cast());
        arr.iter()
            .filter_map(|item| item.downcast::<CFString>().map(|s| s.to_string()))
            .collect()
    }
}

fn ax_string_array_attr(element: AXUIElementRef, attr: &str) -> Vec<String> {
    let Some(raw) = ax_copy_attr(element, attr) else {
        return Vec::new();
    };
    // SAFETY: Ownership transferred from ax_copy_attr (Create rule).
    let cf = unsafe { CFType::wrap_under_create_rule(raw) };
    parse_cf_string_array(&cf)
}

/// Returns `true` when `AXDOMClassList` or `AXRoleDescription` identifies a virtual-editor
/// input host (VS Code / Monaco `native-edit-context` or `inputarea`, CodeMirror `cm-content`,
/// Ace `ace_text-input`, xterm.js `xterm-helper-textarea`) whose `AXValue` setter does not
/// commit edits to the underlying virtual buffer model.
pub(crate) fn is_virtual_editor_field(classes: &[String], role_description: Option<&str>) -> bool {
    if classes.iter().any(|c| {
        let lower = c.trim().to_ascii_lowercase();
        matches!(
            lower.as_str(),
            "native-edit-context"
                | "inputarea"
                | "monaco-mouse-cursor-text"
                | "cm-content"
                | "ace_text-input"
                | "xterm-helper-textarea"
        )
    }) {
        return true;
    }
    role_description.is_some_and(|desc| {
        let lower = desc.trim().to_ascii_lowercase();
        matches!(lower.as_str(), "editor" | "code editor")
    })
}

/// Attempts silent background insertion into a virtual-editor proxy textarea via `AXSelectedText`.
/// Returns `true` only when `AXSelectedText` is writable, succeeds, and the observed `AXValue`
/// actually reflects the inserted text; returns `false` when untouched so caller can safely
/// fall back to foreground keystrokes without double-typing.
fn verify_virtual_editor_selected_text_with(
    text: &str,
    old_value: &str,
    is_settable: impl FnOnce() -> bool,
    set_selected_text: impl FnOnce() -> i32,
    mut read_value: impl FnMut() -> Option<String>,
    mut sleep: impl FnMut(Duration),
) -> bool {
    if text.is_empty() || text.contains(['\n', '\r', '\t']) || !is_settable() {
        return false;
    }
    if set_selected_text() != 0 {
        return false;
    }
    for _ in 0..8 {
        if let Some(cur) = read_value() {
            if cur != old_value && cur.contains(text) {
                return true;
            }
        }
        sleep(Duration::from_millis(15));
    }
    false
}

fn try_virtual_editor_selected_text_insert(
    el: AXUIElementRef,
    text: &str,
    old_value: &str,
) -> bool {
    let attr = CFString::new("AXSelectedText");
    verify_virtual_editor_selected_text_with(
        text,
        old_value,
        || {
            let mut writable = 0;
            // SAFETY: Retained AXUIElementRef and CFString; output is a Darwin Boolean.
            let rc =
                unsafe { AXUIElementIsAttributeSettable(el, attr.as_CFTypeRef(), &mut writable) };
            rc == 0 && writable != 0
        },
        || {
            let replacement = CFString::new(text);
            // SAFETY: Retained AXUIElementRef and CFString live through the AX call.
            unsafe {
                AXUIElementSetAttributeValue(el, attr.as_CFTypeRef(), replacement.as_CFTypeRef())
            }
        },
        || ax_string_attr(el, "AXValue"),
        std::thread::sleep,
    )
}

fn focused_field(app: &OwnedAxRef, window: u32) -> Option<OwnedAxRef> {
    if let Some(raw) = ax_copy_attr(app.0, "AXFocusedUIElement") {
        return Some(OwnedAxRef(raw as AXUIElementRef));
    }
    // Newly opened or background Electron/Chromium windows can report focus only on the field
    // deep inside the target AXWindow (e.g. VS Code Monaco AXTextArea at depth 31).
    let target_win = ax_tree::find_target_ax_window(app.0, u64::from(window));
    let walk_root = target_win.as_ref().map_or(app.0, |w| w.0);
    ax_tree::find_focused_text_field_in_tree(
        walk_root,
        FOCUSED_FIELD_MAX_DEPTH,
        FOCUSED_FIELD_MAX_VISITED,
    )
}

/// False means the control does not support this edit. Never replay an
/// unconfirmed write as keystrokes, even when the document changes on input.
pub(super) fn insert(pid: i32, window: u32, text: &str) -> Result<bool> {
    let app = application(pid, window)?;
    let Some(field) = focused_field(&app, window) else {
        return Ok(false);
    };
    let Some(parent) = ax_copy_attr(field.0, "AXWindow") else {
        return Ok(false);
    };
    let owner = OwnedAxRef(parent as AXUIElementRef);
    let mut id = 0;
    // SAFETY: AXWindow is an owned reference to the field's containing window.
    if unsafe { _AXUIElementGetWindow(owner.0, &mut id) } != 0 || id != window {
        return Err(failure(
            "The field is outside the requested browser window.",
        ));
    }
    let el = field.0;
    if !matches!(
        ax_string_attr(el, "AXRole").as_deref(),
        Some("AXTextField" | "AXTextArea")
    ) || ax_string_attr(el, "AXSubrole").as_deref() == Some("AXSecureTextField")
        || ax_bool_attr(el, "AXFocused") != Some(true)
    {
        return Ok(false);
    }
    let selection =
        || ax_extract_value::<CFRangeC>(el, "AXSelectedTextRange", K_AX_VALUE_CFRANGE_TYPE);
    let value = || ax_string_attr(el, "AXValue");
    let dom_classes = ax_string_array_attr(el, "AXDOMClassList");
    let role_desc = ax_string_attr(el, "AXRoleDescription");
    if is_virtual_editor_field(&dom_classes, role_desc.as_deref()) {
        let old = value().unwrap_or_default();
        if try_virtual_editor_selected_text_insert(el, text, &old) {
            return Ok(true);
        }
        // Virtual editor proxy textareas (Monaco/Ace/xterm.js) reject or revert programmatic
        // AXValue writes; report unsupported so the caller falls back cleanly to keystrokes.
        return Ok(false);
    }
    let (Some(range), Some(old)) = (selection(), value()) else {
        return Ok(false);
    };
    let (next, caret) = splice(&old, range, text)
        .ok_or_else(|| failure("Browser selection changed. Refresh before typing."))?;
    let attr = CFString::new("AXValue");
    let mut writable = 0;
    // SAFETY: The field is retained and the output is a Darwin Boolean.
    if unsafe { AXUIElementIsAttributeSettable(el, attr.as_CFTypeRef(), &mut writable) } != 0
        || writable == 0
    {
        return Ok(false);
    }
    let replacement = CFString::new(&next);
    if ax_bool_attr(el, "AXFocused") != Some(true)
        || value().as_ref() != Some(&old)
        || selection() != Some(range)
    {
        return Err(failure("Browser text changed during input. No edit made."));
    }
    // SAFETY: The retained field and both strings outlive the AX call.
    let rc = unsafe {
        AXUIElementSetAttributeValue(el, attr.as_CFTypeRef(), replacement.as_CFTypeRef())
    };
    if matches!(rc, -25205 | -25208) {
        return Ok(false);
    }
    if rc == 0 {
        let mut restoring = false;
        for _ in 0..50 {
            if value().as_ref() == Some(&next) {
                // Chromium moves the caret to the end when assigning AXValue.
                if selection() == Some(caret) {
                    return Ok(true);
                }
                if !restoring {
                    match classify_caret_restore_rc(ax_set_range(el, caret)) {
                        CaretRestore::Restored => restoring = true,
                        CaretRestore::Unsupported => return Ok(true),
                        CaretRestore::Failed => break,
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    Err(failure(
        "Could not confirm the browser edit. Inspect the field before retrying.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Opt-in only. Use the dedicated local Chrome for Testing fixture in
    // TC-RCB-22. Never direct test input at the user's browser or its profile.
    #[test]
    fn chrome_fixture_replaces_selection_and_checks_exact_window() {
        let Ok(id) = std::env::var("BIFROST_TEST_CHROMIUM_PID") else {
            return;
        };
        let pid: i32 = id.parse().unwrap();
        let window = macos_capture::list_on_screen_windows_checked()
            .unwrap()
            .into_iter()
            .find(|w| {
                w.pid == pid as u32
                    && w.bundle_id.as_deref() == Some("com.google.chrome.for.testing")
                    && w.title == "Bifrost AX input fixture"
            })
            .unwrap()
            .id as u32;
        let app = application(pid, window).unwrap();
        let el = focused_field(&app, window).unwrap();
        let value = || ax_string_attr(el.0, "AXValue").unwrap();
        assert_eq!(value(), "A😊Z");
        assert!(insert(pid, 0, "bad").is_err());
        assert!(ensure_foreground(pid, 0).is_err());
        let before = macos_objc::frontmost_application().map(|a| a.pid);
        let backend = MacOsComputerBackend::default();
        use crate::computer::window_target::{with_destination, Destination};
        let dest = Destination {
            pid,
            chromium_window: Some(window),
            window_id: window,
            ..Default::default()
        };
        with_destination(Some(dest), || {
            backend.type_text("你🌱").unwrap();
            assert_eq!(value(), "A你🌱Z");
            backend.type_text("!").unwrap();
            assert_eq!(value(), "A你🌱!Z");
            assert_eq!(before, macos_objc::frontmost_application().map(|a| a.pid));
            // The local fixture deliberately rejects '~'. No foreground
            // replay is allowed when the renderer transforms an AX edit.
            assert!(backend.type_text("~").is_err());
            assert_eq!(value(), "A你🌱!Z");
            assert_eq!(before, macos_objc::frontmost_application().map(|a| a.pid));
            if std::env::var("BIFROST_TEST_CHROMIUM_FOREGROUND").as_deref() == Ok("1") {
                let tree = backend
                    .get_ax_tree(None, Some(pid as u32), AxQueryOptions::default())
                    .unwrap();
                let button = tree
                    .elements
                    .iter()
                    .find(|e| e.name.as_deref() == Some("Key handler") && e.role == "AXButton")
                    .unwrap();
                let bounds = button.bounds.as_ref().unwrap();
                let (x, y) = (
                    bounds.x + bounds.width / 2.0,
                    bounds.y + bounds.height / 2.0,
                );
                backend
                    .scroll_with_unit(Some(x), Some(y), ScrollDirection::Down, 1, ScrollUnit::Line)
                    .unwrap();
                // An invalid process has no AX hit target. Out-of-bounds points can still hit a browser root.
                assert!(!backend.ax_press_at(i32::MAX, x, y).unwrap());
                assert!(backend.ax_press_at(pid, x, y).unwrap());
                assert!(backend.ax_press(button.index).unwrap());
                std::thread::sleep(Duration::from_millis(150));
                backend.type_text("ab").unwrap();
                backend
                    .press_key(&crate::keymap::parse_key_chord("Right").unwrap())
                    .unwrap();
                std::thread::sleep(Duration::from_millis(250));
                let tree = backend
                    .get_ax_tree(None, Some(pid as u32), AxQueryOptions::default())
                    .unwrap();
                if let Some(old) =
                    before.filter(|_| ax_bool_attr(app.0, "AXFrontmost") == Some(true))
                {
                    macos_objc::activate_running_application_by_pid(old);
                }
                assert!(tree
                    .elements
                    .iter()
                    .any(|e| e.value.as_deref() == Some("a|b|ArrowRight")));
            }
        });
    }

    #[test]
    fn ambiguous_ax_press_errors_do_not_permit_a_second_click() {
        assert!(MacOsComputerBackend::press_result(0).unwrap());
        for unsupported in [-25206, -25208] {
            assert!(!MacOsComputerBackend::press_result(unsupported).unwrap());
        }
        assert!(MacOsComputerBackend::press_result(-25204).is_err());
    }

    #[test]
    fn edits_use_utf16_offsets_and_reject_stale_or_split_ranges() {
        let edit = |location, length| splice("a😊文", CFRangeC { location, length }, "你🌱");
        for (start, len, expected, pos) in [
            (1, 2, "a你🌱文", 4),
            (3, 0, "a😊你🌱文", 6),
            (0, 4, "你🌱", 3),
            (4, 0, "a😊文你🌱", 7),
        ] {
            let (v, r) = edit(start, len).unwrap();
            assert_eq!((v.as_str(), r.location, r.length), (expected, pos, 0));
        }
        for (start, len) in [
            (-1, 0),
            (0, -1),
            (2, 0),
            (1, 1),
            (4, 1),
            (5, 0),
            (isize::MAX, 1),
        ] {
            assert!(edit(start, len).is_none());
        }
    }

    #[test]
    fn caret_restore_rc_distinguishes_success_unsupported_and_failure() {
        assert_eq!(classify_caret_restore_rc(0), CaretRestore::Restored);
        assert_eq!(classify_caret_restore_rc(-25205), CaretRestore::Unsupported);
        assert_eq!(classify_caret_restore_rc(-25208), CaretRestore::Unsupported);
        assert_eq!(classify_caret_restore_rc(-25204), CaretRestore::Failed);
    }

    #[test]
    fn detects_virtual_editor_proxy_dom_classes_without_matching_standard_inputs() {
        assert!(is_virtual_editor_field(
            &["native-edit-context".into()],
            None
        ));
        assert!(is_virtual_editor_field(
            &["inputarea".into(), "monaco-mouse-cursor-text".into()],
            None
        ));
        assert!(is_virtual_editor_field(&["cm-content".into()], None));
        assert!(is_virtual_editor_field(&["ace_text-input".into()], None));
        assert!(is_virtual_editor_field(
            &["xterm-helper-textarea".into()],
            None
        ));
        assert!(is_virtual_editor_field(&[], Some("editor")));
        assert!(is_virtual_editor_field(&[], Some("Code Editor")));
        assert!(!is_virtual_editor_field(
            &["form-control".into(), "text-input".into()],
            Some("text area")
        ));
        assert!(!is_virtual_editor_field(&[], None));
        const { assert!(FOCUSED_FIELD_MAX_DEPTH >= 36) };
        assert!(ax_string_array_attr(std::ptr::null_mut(), "AXDOMClassList").is_empty());
        assert!(!try_virtual_editor_selected_text_insert(
            std::ptr::null_mut(),
            "",
            ""
        ));
        assert!(!try_virtual_editor_selected_text_insert(
            std::ptr::null_mut(),
            "a\nb",
            ""
        ));
        assert!(!try_virtual_editor_selected_text_insert(
            std::ptr::null_mut(),
            "hello",
            ""
        ));

        // parse_cf_string_array handles CFArray<CFString> and rejects non-array CFType.
        let arr = CFArray::from_CFTypes(&[
            CFString::new("native-edit-context").as_CFType(),
            CFString::new("monaco-mouse-cursor-text").as_CFType(),
        ])
        .as_CFType();
        assert_eq!(
            parse_cf_string_array(&arr),
            vec!["native-edit-context", "monaco-mouse-cursor-text"]
        );
        assert!(parse_cf_string_array(&CFString::new("not-array").as_CFType()).is_empty());

        // verify_virtual_editor_selected_text_with covers settable/rc/verified/unverified branches.
        assert!(!verify_virtual_editor_selected_text_with(
            "abc",
            "",
            || false,
            || 0,
            || Some("abc".into()),
            |_| {}
        ));
        assert!(!verify_virtual_editor_selected_text_with(
            "abc",
            "",
            || true,
            || -25205,
            || Some("abc".into()),
            |_| {}
        ));
        let mut polls = 0usize;
        assert!(verify_virtual_editor_selected_text_with(
            "abc",
            "\n",
            || true,
            || 0,
            || {
                polls += 1;
                if polls < 2 {
                    Some("\n".into())
                } else {
                    Some("abc\n".into())
                }
            },
            |_| {}
        ));
        assert!(!verify_virtual_editor_selected_text_with(
            "abc",
            "\n",
            || true,
            || 0,
            || Some("\n".into()),
            |_| {}
        ));

        // is_foreground_window and focused_field error/none safety on invalid window IDs.
        assert!(is_foreground_window(0, 0).is_err());
        let app = OwnedAxRef(unsafe { AXUIElementCreateApplication(std::process::id() as i32) });
        assert!(focused_field(&app, 0).is_none());
    }
}
