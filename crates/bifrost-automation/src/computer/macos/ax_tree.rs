//! Bounded AX document lookup and snapshot traversal.
use super::*;
use core_foundation_sys::array::{CFArrayGetTypeID, CFArrayRef};
use core_foundation_sys::base::{CFGetTypeID, CFTypeID};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCopyMultipleAttributeValues(
        element: AXUIElementRef,
        attributes: CFArrayRef,
        options: u32,
        values: *mut CFArrayRef,
    ) -> i32;
    fn AXValueGetTypeID() -> CFTypeID;
}

const K_AX_COPY_MULTIPLE_ATTR_OPTION_NONE: u32 = 0;

const WALK_BATCH_ATTR_NAMES: [&str; 14] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXPlaceholderValue",
    "AXSelectedText",
    "AXFocused",
    "AXEnabled",
    "AXSelected",
    "AXExpanded",
    "AXPosition",
    "AXSize",
    "AXChildren",
];

const FOCUS_PROBE_ATTR_NAMES: [&str; 3] = ["AXRole", "AXFocused", "AXChildren"];

fn make_cf_attr_array(names: &[&str]) -> CFArray<CFString> {
    let strings: Vec<CFString> = names.iter().map(|s| CFString::new(s)).collect();
    CFArray::from_CFTypes(&strings)
}

fn cf_as_string(cf: &CFType) -> Option<String> {
    if let Some(s) = cf.downcast::<CFString>() {
        return Some(s.to_string());
    }
    if let Some(b) = cf.downcast::<CFBoolean>() {
        return Some(bool::from(b).to_string());
    }
    if let Some(n) = cf.downcast::<CFNumber>() {
        return n
            .to_i64()
            .map(|i| i.to_string())
            .or_else(|| n.to_f64().map(|f| f.to_string()));
    }
    None
}

fn cf_as_bool(cf: &CFType) -> Option<bool> {
    cf.downcast::<CFBoolean>().map(bool::from).or_else(|| {
        cf.downcast::<CFNumber>()
            .and_then(|n| n.to_i64())
            .map(|v| v != 0)
    })
}

fn cf_as_ax_value<T: Default>(cf: &CFType, value_type: i32) -> Option<T> {
    let raw = cf.as_CFTypeRef();
    if raw.is_null() {
        return None;
    }
    // SAFETY: Verifies CoreFoundation type ID is AXValue before calling AXValueGetValue.
    unsafe {
        if CFGetTypeID(raw) != AXValueGetTypeID() {
            return None;
        }
        let mut out = T::default();
        AXValueGetValue(raw as AXValueRef, value_type, (&mut out as *mut T).cast()).then_some(out)
    }
}

fn cf_as_children_array(cf: &CFType) -> Option<CFArray<CFType>> {
    let raw = cf.as_CFTypeRef();
    if raw.is_null() {
        return None;
    }
    // SAFETY: Verifies CoreFoundation type ID is CFArray before retaining under Get rule.
    unsafe {
        if CFGetTypeID(raw) != CFArrayGetTypeID() {
            return None;
        }
        Some(CFArray::wrap_under_get_rule(raw.cast()))
    }
}

fn ax_copy_multiple_attrs(
    element: AXUIElementRef,
    attrs: &CFArray<CFString>,
) -> Option<CFArray<CFType>> {
    let mut out: CFArrayRef = std::ptr::null();
    // SAFETY: Valid AXUIElementRef and CFArray<CFString>; non-null output follows Create rule.
    let rc = unsafe {
        AXUIElementCopyMultipleAttributeValues(
            element,
            attrs.as_concrete_TypeRef(),
            K_AX_COPY_MULTIPLE_ATTR_OPTION_NONE,
            &mut out,
        )
    };
    if rc != 0 || out.is_null() {
        return None;
    }
    // SAFETY: Ownership transferred from AXUIElementCopyMultipleAttributeValues.
    let arr: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(out.cast()) };
    (arr.len() == attrs.len()).then_some(arr)
}

struct BatchedNodeAttrs {
    role: String,
    subrole: Option<String>,
    raw_title: Option<String>,
    raw_desc: Option<String>,
    raw_value: Option<String>,
    placeholder: Option<String>,
    raw_selected_text: Option<String>,
    focused: bool,
    disabled: bool,
    selected: bool,
    expanded: Option<bool>,
    bounds: Option<AxRect>,
    children: Option<CFArray<CFType>>,
}

fn parse_batched_node_attrs(vals: &CFArray<CFType>) -> BatchedNodeAttrs {
    let get = |idx: isize| vals.get(idx);
    let role = get(0)
        .and_then(|v| cf_as_string(&v))
        .unwrap_or_else(|| "AXUnknown".to_string());
    let subrole = get(1).and_then(|v| cf_as_string(&v));
    let is_secure = is_secure_text_field(&role, subrole.as_deref());
    let raw_title = if is_secure {
        None
    } else {
        get(2).and_then(|v| cf_as_string(&v))
    };
    let raw_desc = get(3).and_then(|v| cf_as_string(&v));
    let raw_value = get(4).and_then(|v| cf_as_string(&v));
    let placeholder = get(5).and_then(|v| cf_as_string(&v));
    let raw_selected_text = if is_secure {
        None
    } else {
        get(6).and_then(|v| cf_as_string(&v))
    };
    let focused = get(7).and_then(|v| cf_as_bool(&v)).unwrap_or(false);
    let disabled = get(8).and_then(|v| cf_as_bool(&v)).is_some_and(|e| !e);
    let selected = get(9).and_then(|v| cf_as_bool(&v)).unwrap_or(false);
    let expanded = get(10).and_then(|v| cf_as_bool(&v));
    let bounds = get(11)
        .and_then(|v| cf_as_ax_value::<CGPoint>(&v, K_AX_VALUE_CGPOINT_TYPE))
        .zip(get(12).and_then(|v| cf_as_ax_value::<CGSize>(&v, K_AX_VALUE_CGSIZE_TYPE)))
        .and_then(|(pt, sz)| {
            (sz.width > 0.0 && sz.height > 0.0).then_some(AxRect {
                x: pt.x,
                y: pt.y,
                width: sz.width,
                height: sz.height,
            })
        });
    let children = get(13).and_then(|v| cf_as_children_array(&v));
    BatchedNodeAttrs {
        role,
        subrole,
        raw_title,
        raw_desc,
        raw_value,
        placeholder,
        raw_selected_text,
        focused,
        disabled,
        selected,
        expanded,
        bounds,
        children,
    }
}

fn read_batched_node_attrs(
    element: AXUIElementRef,
    batch_attrs: &CFArray<CFString>,
) -> BatchedNodeAttrs {
    if let Some(vals) = ax_copy_multiple_attrs(element, batch_attrs) {
        return parse_batched_node_attrs(&vals);
    }

    // Fallback for legacy accessibility providers that do not support multi-attribute copy.
    let role = ax_string_attr(element, "AXRole").unwrap_or_else(|| "AXUnknown".to_string());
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
    let focused = ax_bool_attr(element, "AXFocused").unwrap_or(false);
    let disabled = ax_bool_attr(element, "AXEnabled").is_some_and(|e| !e);
    let selected = ax_bool_attr(element, "AXSelected").unwrap_or(false);
    let expanded = ax_bool_attr(element, "AXExpanded");
    let bounds = ax_bounds(element);
    let children = ax_copy_attr(element, "AXChildren")
        .map(|raw| unsafe { CFArray::wrap_under_create_rule(raw.cast()) });
    BatchedNodeAttrs {
        role,
        subrole,
        raw_title,
        raw_desc,
        raw_value,
        placeholder,
        raw_selected_text,
        focused,
        disabled,
        selected,
        expanded,
        bounds,
        children,
    }
}

/// Pure, bounded, cycle-safe DFS for locating the single focused `AXTextField` or `AXTextArea`.
fn find_focused_text_field_with<N, F>(
    root: N,
    max_depth: usize,
    max_visited: usize,
    mut read_node: F,
) -> Option<N>
where
    N: Eq + Hash + Clone,
    F: FnMut(&N) -> (Option<String>, bool, Vec<N>),
{
    struct Probe<N> {
        max_depth: usize,
        max_visited: usize,
        visited: HashSet<N>,
        found: Option<N>,
        ambiguous: bool,
    }
    fn dfs<N, F>(probe: &mut Probe<N>, node: N, depth: usize, read_node: &mut F)
    where
        N: Eq + Hash + Clone,
        F: FnMut(&N) -> (Option<String>, bool, Vec<N>),
    {
        if probe.ambiguous || depth > probe.max_depth || probe.visited.len() >= probe.max_visited {
            return;
        }
        if !probe.visited.insert(node.clone()) {
            return;
        }
        let (role, focused, children) = read_node(&node);
        if let Some(ref r) = role {
            if (depth > 0 && r == "AXApplication")
                || matches!(r.as_str(), "AXMenuBar" | "AXMenuBarItem")
            {
                return;
            }
            if focused && matches!(r.as_str(), "AXTextField" | "AXTextArea") {
                if probe.found.is_some() {
                    probe.ambiguous = true;
                    return;
                }
                probe.found = Some(node);
            }
        }
        if depth >= probe.max_depth {
            return;
        }
        for child in children {
            if probe.ambiguous || probe.visited.len() >= probe.max_visited {
                break;
            }
            dfs(probe, child, depth + 1, read_node);
        }
    }

    let mut probe = Probe {
        max_depth,
        max_visited,
        visited: HashSet::new(),
        found: None,
        ambiguous: false,
    };
    dfs(&mut probe, root, 0, &mut read_node);
    (!probe.ambiguous).then_some(probe.found).flatten()
}

/// Fast, bounded, cycle-safe DFS for locating the single focused `AXTextField` or `AXTextArea`
/// inside a target window (reaching deep Electron/Chromium trees such as VS Code at depth 31+).
pub(super) fn find_focused_text_field_in_tree(
    root: AXUIElementRef,
    max_depth: usize,
    max_visited: usize,
) -> Option<OwnedAxRef> {
    if root.is_null() {
        return None;
    }
    let probe_attrs = make_cf_attr_array(&FOCUS_PROBE_ATTR_NAMES);
    // SAFETY: Retaining non-null root AXUIElementRef for OwnedAxRef graph traversal.
    let owned_root = unsafe { OwnedAxRef::retain(root) };
    find_focused_text_field_with(owned_root, max_depth, max_visited, |node| {
        let (role, focused, children_arr) =
            if let Some(vals) = ax_copy_multiple_attrs(node.0, &probe_attrs) {
                (
                    vals.get(0).and_then(|v| cf_as_string(&v)),
                    vals.get(1).and_then(|v| cf_as_bool(&v)).unwrap_or(false),
                    vals.get(2).and_then(|v| cf_as_children_array(&v)),
                )
            } else {
                (
                    ax_string_attr(node.0, "AXRole"),
                    ax_bool_attr(node.0, "AXFocused").unwrap_or(false),
                    ax_copy_attr(node.0, "AXChildren")
                        .map(|raw| unsafe { CFArray::wrap_under_create_rule(raw.cast()) }),
                )
            };
        let children = children_arr
            .map(|arr| {
                arr.iter()
                    .filter(|c| !c.as_CFTypeRef().is_null())
                    .map(|c| unsafe { OwnedAxRef::retain(c.as_CFTypeRef() as AXUIElementRef) })
                    .collect()
            })
            .unwrap_or_default();
        (role, focused, children)
    })
}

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
    let batch_attrs = make_cf_attr_array(&WALK_BATCH_ATTR_NAMES);
    walk_ax_with_attrs(element, depth, state, &batch_attrs);
}

fn walk_ax_with_attrs(
    element: AXUIElementRef,
    depth: usize,
    state: &mut AxWalkState,
    batch_attrs: &CFArray<CFString>,
) {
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

    let node = read_batched_node_attrs(element, batch_attrs);
    // Chromium/Edge can expose nested AXApplication proxies inside AXChildren even when their
    // underlying CF references differ; an AXApplication is only valid as the depth-0 root.
    if depth > 0 && node.role == "AXApplication" {
        return;
    }
    if should_skip_ax_subtree(&node.role, state.include_menu_bar) {
        return;
    }
    let is_app_root = depth == 0 && node.role == "AXApplication";
    let is_secure = is_secure_text_field(&node.role, node.subrole.as_deref());
    let (title, desc, value, selected_text) = redact_secure_ax_fields(
        &node.role,
        node.subrole.as_deref(),
        node.raw_title,
        node.raw_desc,
        node.raw_value,
        node.raw_selected_text,
    );
    let mut focused = node.focused;
    let name = title.or_else(|| desc.clone());
    let actions = ax_actions(element);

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
        || non_empty(&node.placeholder)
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
            role: node.role,
            subrole: node.subrole,
            name,
            value,
            placeholder: node.placeholder,
            description: desc,
            focused,
            disabled: node.disabled,
            selected: node.selected,
            expanded: node.expanded,
            selected_text,
            actions,
            bounds: node.bounds,
            backend_id: None,
            frame_id: None,
        });
    }

    if let Some(children) = node.children {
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
                walk_ax_with_attrs(
                    child.as_CFTypeRef() as AXUIElementRef,
                    depth + 1,
                    state,
                    batch_attrs,
                );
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
                walk_ax_with_attrs(
                    win.as_CFTypeRef() as AXUIElementRef,
                    depth + 1,
                    state,
                    batch_attrs,
                );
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

    #[test]
    fn batched_cf_attr_converters_and_parser_cover_all_types_and_secure_redaction() {
        let cf_str = CFString::new("AXTextArea").as_CFType();
        let cf_true = CFBoolean::true_value().as_CFType();
        let cf_false = CFBoolean::false_value().as_CFType();
        let cf_int = CFNumber::from(42i64).as_CFType();
        let cf_float = CFNumber::from(3.5f64).as_CFType();
        let cf_zero = CFNumber::from(0i64).as_CFType();
        let empty_children = CFArray::<CFType>::from_CFTypes(&[]).as_CFType();

        assert_eq!(cf_as_string(&cf_str).as_deref(), Some("AXTextArea"));
        assert_eq!(cf_as_string(&cf_true).as_deref(), Some("true"));
        assert_eq!(cf_as_string(&cf_int).as_deref(), Some("42"));
        assert_eq!(cf_as_string(&cf_float).as_deref(), Some("3.5"));
        assert_eq!(cf_as_string(&empty_children), None);

        assert_eq!(cf_as_bool(&cf_true), Some(true));
        assert_eq!(cf_as_bool(&cf_false), Some(false));
        assert_eq!(cf_as_bool(&cf_int), Some(true));
        assert_eq!(cf_as_bool(&cf_zero), Some(false));
        assert_eq!(cf_as_bool(&cf_str), None);

        let pt = CGPoint { x: 10.0, y: 20.0 };
        let sz = CGSize {
            width: 300.0,
            height: 200.0,
        };
        let pt_cf = unsafe {
            let raw = AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&pt as *const CGPoint).cast());
            CFType::wrap_under_create_rule(raw.cast())
        };
        let sz_cf = unsafe {
            let raw = AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&sz as *const CGSize).cast());
            CFType::wrap_under_create_rule(raw.cast())
        };
        assert!(cf_as_ax_value::<CGPoint>(&cf_str, K_AX_VALUE_CGPOINT_TYPE).is_none());
        let parsed_pt = cf_as_ax_value::<CGPoint>(&pt_cf, K_AX_VALUE_CGPOINT_TYPE).unwrap();
        assert_eq!((parsed_pt.x, parsed_pt.y), (10.0, 20.0));
        assert!(cf_as_children_array(&cf_str).is_none());
        assert_eq!(cf_as_children_array(&empty_children).unwrap().len(), 0);

        // Full 14-element batch array for a regular AXTextArea.
        let batch_regular = CFArray::from_CFTypes(&[
            CFString::new("AXTextArea").as_CFType(),
            CFString::new("AXStandard").as_CFType(),
            CFString::new("Title").as_CFType(),
            CFString::new("bg_target.txt").as_CFType(),
            CFString::new("hello").as_CFType(),
            CFString::new("placeholder").as_CFType(),
            CFString::new("hel").as_CFType(),
            CFBoolean::true_value().as_CFType(),
            CFBoolean::false_value().as_CFType(),
            CFBoolean::true_value().as_CFType(),
            CFBoolean::false_value().as_CFType(),
            pt_cf.clone(),
            sz_cf.clone(),
            empty_children.clone(),
        ]);
        let parsed = parse_batched_node_attrs(&batch_regular);
        assert_eq!(parsed.role, "AXTextArea");
        assert_eq!(parsed.subrole.as_deref(), Some("AXStandard"));
        assert_eq!(parsed.raw_title.as_deref(), Some("Title"));
        assert_eq!(parsed.raw_desc.as_deref(), Some("bg_target.txt"));
        assert_eq!(parsed.raw_value.as_deref(), Some("hello"));
        assert_eq!(parsed.placeholder.as_deref(), Some("placeholder"));
        assert_eq!(parsed.raw_selected_text.as_deref(), Some("hel"));
        assert!(parsed.focused && parsed.disabled && parsed.selected);
        assert_eq!(parsed.expanded, Some(false));
        assert_eq!(
            parsed.bounds,
            Some(AxRect {
                x: 10.0,
                y: 20.0,
                width: 300.0,
                height: 200.0
            })
        );
        assert_eq!(parsed.children.unwrap().len(), 0);

        // Secure field omits raw_title and raw_selected_text even in batched parsing.
        let batch_secure = CFArray::from_CFTypes(&[
            CFString::new("AXTextField").as_CFType(),
            CFString::new("AXSecureTextField").as_CFType(),
            CFString::new("secret-title").as_CFType(),
            CFString::new("Password").as_CFType(),
            CFString::new("p@ss").as_CFType(),
            CFString::new("Enter").as_CFType(),
            CFString::new("p@").as_CFType(),
            CFBoolean::false_value().as_CFType(),
            CFBoolean::true_value().as_CFType(),
            CFBoolean::false_value().as_CFType(),
            CFBoolean::true_value().as_CFType(),
            pt_cf,
            sz_cf,
            empty_children,
        ]);
        let sec = parse_batched_node_attrs(&batch_secure);
        assert_eq!(sec.raw_title, None);
        assert_eq!(sec.raw_selected_text, None);
        assert!(!sec.disabled);
    }

    #[test]
    fn focused_text_field_dfs_finds_depth_31_electron_editor_and_guards_cycles_and_ambiguity() {
        // Deep 31-level Electron tree with a cycle back to root and skipped AXMenuBar / nested AXApplication.
        let found = find_focused_text_field_with(0usize, 40, 2500, |&id| match id {
            0 => (Some("AXWindow".into()), false, vec![99, 98, 1]),
            99 => (Some("AXMenuBar".into()), false, vec![100]),
            98 => (Some("AXApplication".into()), false, vec![101]),
            100 | 101 => (Some("AXTextArea".into()), true, vec![]),
            n if (1..31).contains(&n) => (Some("AXGroup".into()), false, vec![0, n + 1]),
            31 => (Some("AXTextArea".into()), true, vec![]),
            _ => (None, false, vec![]),
        });
        assert_eq!(found, Some(31));

        // Depth limit 24 misses depth 31.
        let missed = find_focused_text_field_with(0usize, 24, 2500, |&id| {
            if id < 31 {
                (Some("AXGroup".into()), false, vec![id + 1])
            } else {
                (Some("AXTextArea".into()), true, vec![])
            }
        });
        assert_eq!(missed, None);

        // Two focused fields -> ambiguous -> None.
        let ambig = find_focused_text_field_with(0usize, 10, 100, |&id| match id {
            0 => (Some("AXWindow".into()), false, vec![1, 2]),
            1 | 2 => (Some("AXTextField".into()), true, vec![]),
            _ => (None, false, vec![]),
        });
        assert_eq!(ambig, None);

        // max_visited cap terminates traversal mid-children and at depth entry.
        let capped = find_focused_text_field_with(0usize, 10, 2, |&id| match id {
            0 => (Some("AXWindow".into()), false, vec![1, 2, 3]),
            1 => (Some("AXGroup".into()), false, vec![4]),
            _ => (Some("AXTextField".into()), true, vec![]),
        });
        assert_eq!(capped, None);
        let zero_cap = find_focused_text_field_with(0usize, 10, 0, |_| {
            (Some("AXTextField".into()), true, vec![])
        });
        assert_eq!(zero_cap, None);

        // Null AX root safely returns None; real self-app PID runs cleanly without panic.
        assert!(find_focused_text_field_in_tree(std::ptr::null_mut(), 40, 100).is_none());
        let app = OwnedAxRef(unsafe { AXUIElementCreateApplication(std::process::id() as i32) });
        let _ = find_focused_text_field_in_tree(app.0, 2, 10);
    }
}
