//! Bounded AX document lookup and snapshot traversal.
use super::*;

pub(crate) const SECURE_FIELD_REDACTED: &str = "[REDACTED]";

pub(crate) fn is_secure_text_field(role: &str, subrole: Option<&str>) -> bool {
    role.eq_ignore_ascii_case("AXSecureTextField")
        || subrole.is_some_and(|s| s.eq_ignore_ascii_case("AXSecureTextField"))
}

pub(super) fn is_secure_text_field_element(element: AXUIElementRef) -> bool {
    if element.is_null() {
        return false;
    }
    let role = ax_string_attr(element, "AXRole").unwrap_or_default();
    let subrole = ax_string_attr(element, "AXSubrole");
    is_secure_text_field(&role, subrole.as_deref())
}

/// Redacts sensitive `AXValue`, `AXTitle`, and `AXSelectedText` on `AXSecureTextField` controls
/// so password plaintext can never leak into AX snapshots while keeping safe labels/placeholders.
pub(crate) fn redact_secure_ax_fields(
    role: &str,
    subrole: Option<&str>,
    title: Option<String>,
    desc: Option<String>,
    value: Option<String>,
    selected_text: Option<String>,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    if !is_secure_text_field(role, subrole) {
        return (title, desc, value, selected_text);
    }
    let redacted_value = value
        .as_deref()
        .filter(|v| !v.is_empty())
        .map(|_| SECURE_FIELD_REDACTED.to_string());
    (None, desc, redacted_value, None)
}

pub(super) fn ax_element_doc_text(element: AXUIElementRef, max_chars: usize) -> Option<String> {
    if is_secure_text_field_element(element) {
        return None;
    }
    ax_string_attr(element, "AXValue")
        .and_then(|s| truncate_document_text(&s, max_chars))
        .or_else(|| {
            ax_string_attr(element, "AXDocument")
                .and_then(|s| truncate_document_text(&s, max_chars))
        })
}

pub(super) fn find_document_text_in_tree(
    element: AXUIElementRef,
    depth: usize,
    visited: &mut usize,
    visited_refs: &mut HashSet<OwnedAxRef>,
    max_chars: usize,
) -> Option<String> {
    if element.is_null() || depth > 10 || *visited >= 400 {
        return None;
    }
    // SAFETY: Retaining valid non-null AXUIElementRef to break cyclic AX trees (e.g. Chromium).
    if !visited_refs.insert(unsafe { OwnedAxRef::retain(element) }) {
        return None;
    }
    *visited += 1;
    if let Some(role) = ax_string_attr(element, "AXRole") {
        if depth > 0 && role == "AXApplication" {
            return None;
        }
        if matches!(role.as_str(), "AXTextArea" | "AXWebArea") {
            if let Some(text) = ax_element_doc_text(element, max_chars) {
                return Some(text);
            }
        }
    }
    let children_raw = ax_copy_attr(element, "AXChildren")?;
    // SAFETY: Owned CFArray of AXUIElementRef children.
    let children: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(children_raw.cast()) };
    for child in children.iter() {
        if let Some(found) = find_document_text_in_tree(
            child.as_CFTypeRef() as AXUIElementRef,
            depth + 1,
            visited,
            visited_refs,
            max_chars,
        ) {
            return Some(found);
        }
    }
    None
}

fn non_empty(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|v| !v.trim().is_empty())
}

pub(crate) fn should_skip_ax_subtree(role: &str, include_menu_bar: bool) -> bool {
    !include_menu_bar && matches!(role, "AXMenuBar" | "AXMenuBarItem")
}

/// Pure selector for locating a target `window_id` among an application's `AXWindows` list.
pub(crate) fn select_ax_window_index(
    window_ids: &[Option<u64>],
    target_window_id: u64,
) -> Option<usize> {
    window_ids
        .iter()
        .position(|wid| *wid == Some(target_window_id))
}

/// Locates the `AXWindow` matching `target_window_id` under an `AXApplication` root so
/// `computer state --window-id <wid>` only walks that window instead of every background window.
pub(super) fn find_target_ax_window(
    app_root: AXUIElementRef,
    target_window_id: u64,
) -> Option<OwnedAxRef> {
    let windows_raw = (!app_root.is_null()).then(|| ax_copy_attr(app_root, "AXWindows"))??;
    // SAFETY: Owned CFArray of AXUIElementRef windows from AXWindows attribute.
    let windows: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(windows_raw.cast()) };
    let ids: Vec<Option<u64>> = windows
        .iter()
        .map(|w| {
            let mut wnum: u32 = 0;
            // SAFETY: Private Apple SPI returning CGWindowID for an AXUIElement window.
            (unsafe { _AXUIElementGetWindow(w.as_CFTypeRef() as AXUIElementRef, &mut wnum) } == 0)
                .then_some(wnum as u64)
        })
        .collect();
    let matched = windows.get(select_ax_window_index(&ids, target_window_id)? as isize)?;
    // SAFETY: Retaining valid non-null AXUIElementRef before CFArray drops.
    Some(unsafe { OwnedAxRef::retain(matched.as_CFTypeRef() as AXUIElementRef) })
}

pub(super) fn walk_ax(element: AXUIElementRef, depth: usize, state: &mut AxWalkState) {
    if element.is_null() {
        return;
    }
    if depth > state.max_depth {
        state.truncated_by_depth = true;
        state.omitted_nodes = state.omitted_nodes.saturating_add(1);
        return;
    }
    if state.elements.len() >= state.max_nodes {
        state.truncated_by_nodes = true;
        state.omitted_nodes = state.omitted_nodes.saturating_add(1);
        return;
    }
    // SAFETY: Retain element inside `visited` (keyed by CFHash + CFEqual) to prevent cyclic
    // or self-referential AXChildren loops (such as Chromium/Edge AXApplication self-loops).
    if !state.visited.insert(unsafe { OwnedAxRef::retain(element) }) {
        return;
    }

    let role = ax_string_attr(element, "AXRole").unwrap_or_else(|| "AXUnknown".to_string());
    // Chromium/Edge can expose nested AXApplication proxies inside AXChildren even when their
    // underlying CF references differ; an AXApplication is only valid as the depth-0 root.
    if depth > 0 && role == "AXApplication" {
        return;
    }
    if should_skip_ax_subtree(&role, state.include_menu_bar) {
        return;
    }
    let is_app_root = depth == 0 && role == "AXApplication";
    let subrole = ax_string_attr(element, "AXSubrole");
    let is_secure = is_secure_text_field(&role, subrole.as_deref());
    let raw_title = if is_secure {
        None
    } else {
        ax_string_attr(element, "AXTitle")
    };
    let raw_desc = ax_string_attr(element, "AXDescription");
    let raw_value = ax_string_attr(element, "AXValue");
    let placeholder = ax_string_attr(element, "AXPlaceholderValue");
    let raw_selected_text = if is_secure {
        None
    } else {
        ax_string_attr(element, "AXSelectedText")
    };
    let (title, desc, value, selected_text) = redact_secure_ax_fields(
        &role,
        subrole.as_deref(),
        raw_title,
        raw_desc,
        raw_value,
        raw_selected_text,
    );
    let mut focused = ax_bool_attr(element, "AXFocused").unwrap_or(false);
    let disabled = ax_bool_attr(element, "AXEnabled").is_some_and(|e| !e);
    let selected = ax_bool_attr(element, "AXSelected").unwrap_or(false);
    let expanded = ax_bool_attr(element, "AXExpanded");
    let name = title.or_else(|| desc.clone());
    let actions = ax_actions(element);
    let bounds = ax_bounds(element);

    let matches_focused_root = state
        .focused_ref
        .is_some_and(|f| unsafe { CFEqual(element.cast(), f) != 0 });
    if matches_focused_root {
        focused = true;
    }

    let interesting = focused
        || is_secure
        || !actions.is_empty()
        || non_empty(&name)
        || non_empty(&value)
        || non_empty(&placeholder)
        || non_empty(&selected_text)
        || depth <= 1;

    if interesting {
        let index = state.elements.len() + 1;
        if (matches_focused_root || focused) && state.focused_index.is_none() {
            state.focused_index = Some(index);
        }
        // SAFETY: Retaining valid non-null AXUIElementRef for native AX actions.
        state.handles.push(unsafe { OwnedAxRef::retain(element) });
        state.elements.push(AxElement {
            index,
            depth,
            role,
            subrole,
            name,
            value,
            placeholder,
            description: desc,
            focused,
            disabled,
            selected,
            expanded,
            selected_text,
            actions,
            bounds,
            backend_id: None,
            frame_id: None,
        });
    }

    if let Some(children_raw) = ax_copy_attr(element, "AXChildren") {
        // SAFETY: Owned CFArray of AXUIElementRef.
        let children: CFArray<CFType> =
            unsafe { CFArray::wrap_under_create_rule(children_raw.cast()) };
        if !children.is_empty() {
            if depth >= state.max_depth {
                state.truncated_by_depth = true;
                state.omitted_nodes = state.omitted_nodes.saturating_add(children.len() as usize);
                return;
            }
            for (idx, child) in children.iter().enumerate() {
                if state.elements.len() >= state.max_nodes {
                    state.truncated_by_nodes = true;
                    state.omitted_nodes = state
                        .omitted_nodes
                        .saturating_add((children.len() as usize).saturating_sub(idx));
                    break;
                }
                walk_ax(child.as_CFTypeRef() as AXUIElementRef, depth + 1, state);
            }
        }
    }
    if is_app_root && state.elements.len() < state.max_nodes && depth < state.max_depth {
        if let Some(windows_raw) = ax_copy_attr(element, "AXWindows") {
            // SAFETY: Owned CFArray of AXUIElementRef windows; visited set deduplicates any
            // windows already traversed via AXChildren.
            let windows: CFArray<CFType> =
                unsafe { CFArray::wrap_under_create_rule(windows_raw.cast()) };
            for (idx, win) in windows.iter().enumerate() {
                if state.elements.len() >= state.max_nodes {
                    state.truncated_by_nodes = true;
                    state.omitted_nodes = state
                        .omitted_nodes
                        .saturating_add((windows.len() as usize).saturating_sub(idx));
                    break;
                }
                walk_ax(win.as_CFTypeRef() as AXUIElementRef, depth + 1, state);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_text_field_detection_covers_subrole_and_role() {
        assert!(is_secure_text_field(
            "AXTextField",
            Some("AXSecureTextField")
        ));
        assert!(is_secure_text_field(
            "AXTextField",
            Some("axsecuretextfield")
        ));
        assert!(is_secure_text_field("AXSecureTextField", None));
        assert!(!is_secure_text_field("AXTextField", None));
        assert!(!is_secure_text_field("AXTextField", Some("AXSearchField")));
        assert!(!is_secure_text_field_element(std::ptr::null_mut()));
        let app = OwnedAxRef(unsafe { AXUIElementCreateApplication(std::process::id() as i32) });
        assert!(!is_secure_text_field_element(app.0));
        let _ = ax_element_doc_text(app.0, 64);
    }

    #[test]
    fn secure_text_field_redacts_value_title_and_selected_text_while_preserving_description() {
        let (title, desc, value, selected) = redact_secure_ax_fields(
            "AXTextField",
            Some("AXSecureTextField"),
            Some("leaked-secret-title".into()),
            Some("Password".into()),
            Some("SuperSecret123!".into()),
            Some("Secret".into()),
        );
        assert_eq!(title, None);
        assert_eq!(desc.as_deref(), Some("Password"));
        assert_eq!(value.as_deref(), Some(SECURE_FIELD_REDACTED));
        assert_eq!(selected, None);

        // Empty secure field stays None rather than pretending a password is filled.
        let (t2, d2, v2, s2) = redact_secure_ax_fields(
            "AXTextField",
            Some("AXSecureTextField"),
            Some("secret".into()),
            None,
            Some(String::new()),
            None,
        );
        assert_eq!((t2, d2, v2, s2), (None, None, None, None));

        // Non-secure fields pass through untouched.
        let (t3, d3, v3, s3) = redact_secure_ax_fields(
            "AXTextField",
            Some("AXSearchField"),
            Some("Search".into()),
            Some("Search box".into()),
            Some("hello".into()),
            Some("ell".into()),
        );
        assert_eq!(t3.as_deref(), Some("Search"));
        assert_eq!(d3.as_deref(), Some("Search box"));
        assert_eq!(v3.as_deref(), Some("hello"));
        assert_eq!(s3.as_deref(), Some("ell"));
    }
}
