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

fn focused_field(app: &OwnedAxRef, pid: i32) -> Option<OwnedAxRef> {
    if let Some(raw) = ax_copy_attr(app.0, "AXFocusedUIElement") {
        return Some(OwnedAxRef(raw as AXUIElementRef));
    }
    // Newly opened background tabs can report focus only on the field.
    // Keep this bounded lookup separate from the caller's element indices.
    let _scope =
        super::super::ax_scope::AxScopeGuard::enter(super::super::ax_scope::AxScopeContext {
            pid: Some(pid as u32),
            ..Default::default()
        });
    let probe = MacOsComputerBackend::default();
    let tree = probe
        .get_ax_tree(
            None,
            Some(pid as u32),
            AxQueryOptions {
                max_depth: 24,
                max_nodes: 300,
                auto_launch: false,
                include_menu_bar: false,
                window_id: None,
            },
        )
        .ok()?;
    let mut fields = tree
        .elements
        .iter()
        .filter(|e| e.focused && matches!(e.role.as_str(), "AXTextField" | "AXTextArea"));
    let index = fields.next()?.index;
    if fields.next().is_some() {
        return None;
    }
    probe.get_retained_handle(index)
}

/// False means the control does not support this edit. Never replay an
/// unconfirmed write as keystrokes, even when the document changes on input.
pub(super) fn insert(pid: i32, window: u32, text: &str) -> Result<bool> {
    let app = application(pid, window)?;
    let Some(field) = focused_field(&app, pid) else {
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
        let el = focused_field(&app, pid).unwrap();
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
}
