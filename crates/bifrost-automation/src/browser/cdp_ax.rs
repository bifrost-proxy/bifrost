use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

use crate::ax::{AxElement, AxRect, AxSnapshot};
use crate::browser::cdp_actions::DEFAULT_AX_MAX_NODES;

pub fn is_interactive_ax_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "combobox"
            | "listbox"
            | "option"
            | "checkbox"
            | "radio"
            | "switch"
            | "slider"
            | "spinbutton"
            | "tab"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "treeitem"
            | "textarea"
            | "select"
            | "input"
    )
}

pub const PASSWORD_FIELD_REDACTED: &str = "[REDACTED]";

pub fn collect_child_frame_ids(frame_tree_response: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(root) = frame_tree_response.get("frameTree") {
        collect_child_frames_recursive(root, true, &mut seen, &mut out);
    }
    out
}

/// Extracts `(root_frame_id, child_to_parent_map)` from a CDP `Page.getFrameTree` response.
pub fn collect_frame_parent_map(
    frame_tree_response: &Value,
) -> (Option<String>, HashMap<String, String>) {
    let mut parents = HashMap::new();
    let Some(root) = frame_tree_response.get("frameTree") else {
        return (None, parents);
    };
    let root_id = root
        .pointer("/frame/id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    collect_frame_parents_recursive(root, root_id.as_deref(), &mut parents);
    (root_id, parents)
}

fn collect_frame_parents_recursive(
    node: &Value,
    current_id: Option<&str>,
    parents: &mut HashMap<String, String>,
) {
    let Some(children) = node.get("childFrames").and_then(Value::as_array) else {
        return;
    };
    for child in children {
        let child_id = child
            .pointer("/frame/id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if let (Some(pid), Some(cid)) = (current_id, child_id) {
            parents
                .entry(cid.to_string())
                .or_insert_with(|| pid.to_string());
        }
        collect_frame_parents_recursive(child, child_id, parents);
    }
}

/// Returns `true` when a CDP AX node represents a password / protected input field
/// whose value and bullet-mask length must be redacted to a fixed `[REDACTED]` marker.
pub fn is_password_ax_node(node: &Value, role: &str, subrole: Option<&str>) -> bool {
    if ax_prop_bool(node, "protected") {
        return true;
    }
    if ax_prop_str(node, "inputType")
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("password"))
    {
        return true;
    }
    role.eq_ignore_ascii_case("password")
        || role.eq_ignore_ascii_case("AXSecureTextField")
        || subrole.is_some_and(|s| s.eq_ignore_ascii_case("AXSecureTextField"))
}

fn is_text_input_ax_role(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "textbox" | "searchbox" | "input" | "textarea" | "password" | "axsecuretextfield"
    )
}

/// Returns `true` when an editable text field value consists exclusively of Unicode
/// password mask bullets (`•`, `●`, `∗`, `⦁`), as exposed by Chromium/Edge AX trees
/// for `<input type="password">` nodes that omit `protected` / `inputType`.
pub fn is_masked_password_value(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| matches!(c, '\u{2022}' | '\u{25CF}' | '\u{2217}' | '\u{2981}'))
}

fn is_effective_password_ax_node(
    node: &Value,
    role: &str,
    subrole: Option<&str>,
    password_backend_ids: &HashSet<i64>,
) -> bool {
    if is_password_ax_node(node, role, subrole) {
        return true;
    }
    if node
        .get("backendDOMNodeId")
        .and_then(Value::as_i64)
        .is_some_and(|id| password_backend_ids.contains(&id))
    {
        return true;
    }
    let editable_text = is_text_input_ax_role(role)
        || ax_prop_bool(node, "editable")
        || ax_prop_str(node, "editable").is_some();
    editable_text
        && ax_value_str(node, "value")
            .as_deref()
            .is_some_and(is_masked_password_value)
}

fn has_password_ancestor(
    node_id: &str,
    parent_by_id: &HashMap<&str, &str>,
    password_node_ids: &HashSet<&str>,
) -> bool {
    if password_node_ids.is_empty() {
        return false;
    }
    let mut cur = node_id;
    for _ in 0..8 {
        let Some(&pid) = parent_by_id.get(cur) else {
            break;
        };
        if password_node_ids.contains(pid) {
            return true;
        }
        cur = pid;
    }
    false
}

fn collect_child_frames_recursive(
    node: &Value,
    is_root: bool,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    if !is_root {
        if let Some(id) = node
            .pointer("/frame/id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if seen.insert(id.to_string()) {
                out.push(id.to_string());
            }
        }
    }
    if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
        for child in children {
            collect_child_frames_recursive(child, false, seen, out);
        }
    }
}

fn ax_value_str(node: &Value, field: &str) -> Option<String> {
    json_value_as_trimmed_string(node.pointer(&format!("/{field}/value"))?)
}

fn json_value_as_trimmed_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.trim().to_string()).filter(|t| !t.is_empty()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn ax_prop_value<'a>(node: &'a Value, prop_name: &str) -> Option<&'a Value> {
    node.get("properties")
        .and_then(Value::as_array)?
        .iter()
        .find(|p| p.get("name").and_then(Value::as_str) == Some(prop_name))
        .and_then(|p| p.pointer("/value/value"))
}

fn ax_prop_bool(node: &Value, prop_name: &str) -> bool {
    match ax_prop_value(node, prop_name) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn ax_prop_opt_bool(node: &Value, prop_name: &str) -> Option<bool> {
    match ax_prop_value(node, prop_name) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => Some(true),
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

fn ax_prop_str(node: &Value, prop_name: &str) -> Option<String> {
    ax_prop_value(node, prop_name).and_then(json_value_as_trimmed_string)
}

pub fn parse_cdp_ax_tree(
    nodes: &[Value],
    title: Option<String>,
    url: Option<String>,
) -> AxSnapshot {
    let (elements, omitted) = parse_cdp_ax_nodes_with_stats(nodes, None, DEFAULT_AX_MAX_NODES, 1);
    let focused_element = elements.iter().find(|e| e.focused).map(|e| e.index);
    AxSnapshot {
        title,
        url,
        app: None,
        focused_element,
        elements,
        truncated: omitted > 0,
        truncated_reason: (omitted > 0).then(|| "max_nodes".to_string()),
        omitted_nodes: (omitted > 0).then_some(omitted),
        bounds_omitted: None,
        skipped_frames: Vec::new(),
    }
}

pub fn parse_cdp_ax_nodes(
    nodes: &[Value],
    frame_id: Option<&str>,
    max_nodes: usize,
    start_index: usize,
) -> Vec<AxElement> {
    parse_cdp_ax_nodes_with_stats(nodes, frame_id, max_nodes, start_index).0
}

fn normalize_ws(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_self_labeling_parent_role(role: &str) -> bool {
    is_interactive_ax_role(role) || role.eq_ignore_ascii_case("heading")
}

fn is_static_text_leaf(node: &Value, node_by_id: &HashMap<&str, &Value>) -> bool {
    let Some(children) = node.get("childIds").and_then(Value::as_array) else {
        return true;
    };
    children.iter().filter_map(Value::as_str).all(|cid| {
        let Some(child) = node_by_id.get(cid) else {
            return true;
        };
        if child
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return true;
        }
        matches!(
            ax_value_str(child, "role").as_deref(),
            Some("InlineTextBox" | "LineBreak" | "none")
        )
    })
}

fn is_redundant_leaf_static_text(
    node_id: &str,
    node: &Value,
    name: Option<&str>,
    parent_by_id: &HashMap<&str, &str>,
    node_by_id: &HashMap<&str, &Value>,
) -> bool {
    if !is_static_text_leaf(node, node_by_id) {
        return false;
    }
    let Some(st_raw) = name else {
        return true;
    };
    let st_norm = normalize_ws(st_raw);
    if st_norm.is_empty() {
        return true;
    }
    let mut cur = node_id;
    for _ in 0..5 {
        let Some(&pid) = parent_by_id.get(cur) else {
            break;
        };
        let Some(&parent) = node_by_id.get(pid) else {
            break;
        };
        let ignored = parent
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !ignored {
            let prole = ax_value_str(parent, "role").unwrap_or_else(|| "generic".to_string());
            if is_self_labeling_parent_role(&prole) {
                if let Some(pname) = ax_value_str(parent, "name") {
                    if normalize_ws(&pname).contains(&st_norm) {
                        return true;
                    }
                }
                return false;
            }
            if !matches!(prole.as_str(), "none" | "generic" | "presentation") {
                return false;
            }
        }
        cur = pid;
    }
    false
}

pub fn parse_cdp_ax_nodes_with_stats(
    nodes: &[Value],
    frame_id: Option<&str>,
    max_nodes: usize,
    start_index: usize,
) -> (Vec<AxElement>, usize) {
    let empty = HashSet::new();
    parse_cdp_ax_nodes_with_password_ids(nodes, frame_id, max_nodes, start_index, &empty)
}

pub fn parse_cdp_ax_nodes_with_password_ids(
    nodes: &[Value],
    frame_id: Option<&str>,
    max_nodes: usize,
    start_index: usize,
    password_backend_ids: &HashSet<i64>,
) -> (Vec<AxElement>, usize) {
    parse_cdp_ax_nodes_with_options(
        nodes,
        frame_id,
        max_nodes,
        start_index,
        password_backend_ids,
        false,
    )
}

pub fn parse_cdp_ax_nodes_with_options(
    nodes: &[Value],
    frame_id: Option<&str>,
    max_nodes: usize,
    start_index: usize,
    password_backend_ids: &HashSet<i64>,
    interactive_only: bool,
) -> (Vec<AxElement>, usize) {
    let mut depth_by_id: HashMap<String, usize> = HashMap::new();
    let mut parent_by_id: HashMap<&str, &str> = HashMap::new();
    let mut node_by_id: HashMap<&str, &Value> = HashMap::with_capacity(nodes.len());
    let mut password_node_ids: HashSet<&str> = HashSet::new();
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(first_id) = nodes
        .first()
        .and_then(|n| n.get("nodeId").and_then(Value::as_str))
    {
        depth_by_id.insert(first_id.to_string(), 0);
    }
    for node in nodes {
        let Some(node_id) = node.get("nodeId").and_then(Value::as_str) else {
            continue;
        };
        node_by_id.entry(node_id).or_insert(node);
        let pre_role = ax_value_str(node, "role").unwrap_or_else(|| "generic".to_string());
        let pre_subrole =
            ax_prop_str(node, "roledescription").or_else(|| ax_value_str(node, "subrole"));
        if is_effective_password_ax_node(
            node,
            &pre_role,
            pre_subrole.as_deref(),
            password_backend_ids,
        ) {
            password_node_ids.insert(node_id);
        }
        if let Some(pid) = node.get("parentId").and_then(Value::as_str) {
            parent_by_id.entry(node_id).or_insert(pid);
        }
        let parent_depth = *depth_by_id.get(node_id).unwrap_or(&0);
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            for cid in children.iter().filter_map(Value::as_str) {
                depth_by_id
                    .entry(cid.to_string())
                    .or_insert(parent_depth + 1);
                parent_by_id.entry(cid).or_insert(node_id);
            }
        }
    }

    let mut elements = Vec::new();
    let mut omitted = 0usize;
    for node in nodes {
        if node
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(node_id) = node.get("nodeId").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(node_id.to_string()) {
            continue;
        }
        let role = ax_value_str(node, "role").unwrap_or_else(|| "generic".to_string());
        if role == "InlineTextBox" {
            continue;
        }
        let subrole =
            ax_prop_str(node, "roledescription").or_else(|| ax_value_str(node, "subrole"));
        let is_password = password_node_ids.contains(node_id)
            || is_effective_password_ax_node(node, &role, subrole.as_deref(), password_backend_ids);
        // Suppress bullet-mask StaticText children inside password inputs so masked character
        // counts (e.g. "••••••••") never leak alongside the redacted parent textbox.
        if role == "StaticText" && has_password_ancestor(node_id, &parent_by_id, &password_node_ids)
        {
            continue;
        }
        let name = ax_value_str(node, "name");
        let raw_value = ax_value_str(node, "value");
        let value = if is_password {
            raw_value.map(|_| PASSWORD_FIELD_REDACTED.to_string())
        } else {
            raw_value
        };
        let placeholder =
            ax_prop_str(node, "placeholder").or_else(|| ax_value_str(node, "placeholder"));
        let is_noise = matches!(role.as_str(), "none" | "generic" | "LineBreak")
            && name.is_none()
            && value.is_none()
            && placeholder.is_none();
        if is_noise {
            continue;
        }
        let focused = ax_prop_bool(node, "focused");
        let disabled = ax_prop_bool(node, "disabled");
        let selected = ax_prop_bool(node, "selected") || ax_prop_bool(node, "checked");
        let expanded = ax_prop_opt_bool(node, "expanded");
        if role == "StaticText"
            && value.is_none()
            && placeholder.is_none()
            && !focused
            && !selected
            && expanded.is_none()
            && is_redundant_leaf_static_text(
                node_id,
                node,
                name.as_deref(),
                &parent_by_id,
                &node_by_id,
            )
        {
            continue;
        }
        if interactive_only && !focused && !is_interactive_ax_role(&role) {
            continue;
        }
        if elements.len() >= max_nodes {
            omitted = omitted.saturating_add(1);
            continue;
        }
        let selected_text = if is_password {
            None
        } else {
            ax_prop_str(node, "selectedText")
        };
        elements.push(AxElement {
            index: start_index + elements.len(),
            depth: *depth_by_id.get(node_id).unwrap_or(&0),
            role,
            subrole,
            name,
            value,
            placeholder,
            description: ax_value_str(node, "description"),
            focused,
            disabled,
            selected,
            expanded,
            selected_text,
            actions: Vec::new(),
            bounds: None,
            backend_id: node
                .get("backendDOMNodeId")
                .and_then(Value::as_i64)
                .map(|id| id.to_string()),
            frame_id: frame_id.map(str::to_string),
        });
    }
    (elements, omitted)
}

/// Parsed O(1) layout geometry and in-process frame inventory from `DOMSnapshot.captureSnapshot`.
#[derive(Debug, Default, Clone)]
pub struct DomSnapshotBounds {
    pub root_frame_id: Option<String>,
    pub child_frame_ids: Vec<String>,
    pub bounds_by_backend_id: HashMap<i64, AxRect>,
    pub frame_origins_by_id: HashMap<String, (f64, f64)>,
    pub password_backend_ids: HashSet<i64>,
}

fn resolve_snapshot_string<'a>(strings: &'a [Value], value: Option<&'a Value>) -> Option<&'a str> {
    let v = value?;
    if let Some(idx) = v.as_u64() {
        strings
            .get(idx as usize)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    } else {
        v.as_str().filter(|s| !s.is_empty())
    }
}

fn parse_rect_array(val: &Value) -> Option<[f64; 4]> {
    let arr = val.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    let x = arr[0].as_f64()?;
    let y = arr[1].as_f64()?;
    let w = arr[2].as_f64()?;
    let h = arr[3].as_f64()?;
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return None;
    }
    if w <= 0.0 && h <= 0.0 {
        return None;
    }
    Some([x, y, w, h])
}

/// Parses a `DOMSnapshot.captureSnapshot` response into viewport-relative `AxRect` entries
/// keyed by `backendNodeId`, plus the root and same-process child frame IDs.
pub fn parse_dom_snapshot_bounds(snapshot: &Value) -> Option<DomSnapshotBounds> {
    let documents = snapshot.get("documents").and_then(Value::as_array)?;
    let strings = snapshot
        .get("strings")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if documents.is_empty() {
        return Some(DomSnapshotBounds::default());
    }

    let doc_count = documents.len();
    let mut scroll_offsets = vec![(0.0_f64, 0.0_f64); doc_count];
    let mut doc_node_rects: Vec<HashMap<usize, [f64; 4]>> = vec![HashMap::new(); doc_count];

    for (doc_idx, doc) in documents.iter().enumerate() {
        let sx = doc
            .get("scrollOffsetX")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let sy = doc
            .get("scrollOffsetY")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        scroll_offsets[doc_idx] = (sx, sy);

        if let (Some(node_indices), Some(bounds_arr)) = (
            doc.pointer("/layout/nodeIndex").and_then(Value::as_array),
            doc.pointer("/layout/bounds").and_then(Value::as_array),
        ) {
            let rects = &mut doc_node_rects[doc_idx];
            for (ni_val, b_val) in node_indices.iter().zip(bounds_arr.iter()) {
                let Some(node_idx) = ni_val.as_u64().map(|n| n as usize) else {
                    continue;
                };
                let Some(rect) = parse_rect_array(b_val) else {
                    continue;
                };
                rects.entry(node_idx).or_insert(rect);
            }
        }
    }

    // Compute viewport-relative origin of each embedded same-process document via BFS from root 0.
    let mut doc_origins = vec![(0.0_f64, 0.0_f64); doc_count];
    let mut visited = vec![false; doc_count];
    let mut queue = VecDeque::new();
    visited[0] = true;
    queue.push_back(0usize);

    while let Some(parent_idx) = queue.pop_front() {
        let (p_ox, p_oy) = doc_origins[parent_idx];
        let (p_sx, p_sy) = scroll_offsets[parent_idx];
        let doc = &documents[parent_idx];
        if let (Some(indices), Some(values)) = (
            doc.pointer("/nodes/contentDocumentIndex/index")
                .and_then(Value::as_array),
            doc.pointer("/nodes/contentDocumentIndex/value")
                .and_then(Value::as_array),
        ) {
            for (idx_val, child_val) in indices.iter().zip(values.iter()) {
                let (Some(owner_node_idx), Some(child_doc_idx)) = (
                    idx_val.as_u64().map(|n| n as usize),
                    child_val.as_u64().map(|n| n as usize),
                ) else {
                    continue;
                };
                if child_doc_idx >= doc_count || visited[child_doc_idx] {
                    continue;
                }
                let (owner_x, owner_y) = doc_node_rects[parent_idx]
                    .get(&owner_node_idx)
                    .map(|r| (r[0], r[1]))
                    .unwrap_or((0.0, 0.0));
                doc_origins[child_doc_idx] = (p_ox + owner_x - p_sx, p_oy + owner_y - p_sy);
                visited[child_doc_idx] = true;
                queue.push_back(child_doc_idx);
            }
        }
    }

    let root_frame_id =
        resolve_snapshot_string(strings, documents[0].get("frameId")).map(str::to_string);
    let mut child_frame_ids = Vec::new();
    let mut seen_frames = HashSet::new();
    if let Some(ref root_id) = root_frame_id {
        seen_frames.insert(root_id.clone());
    }
    let mut bounds_by_backend_id = HashMap::new();
    let mut frame_origins_by_id = HashMap::new();
    let mut password_backend_ids = HashSet::new();

    for (doc_idx, doc) in documents.iter().enumerate() {
        if let Some(fid) = resolve_snapshot_string(strings, doc.get("frameId")) {
            let (ox, oy) = doc_origins[doc_idx];
            frame_origins_by_id
                .entry(fid.to_string())
                .or_insert((ox, oy));
            if doc_idx > 0 && seen_frames.insert(fid.to_string()) {
                child_frame_ids.push(fid.to_string());
            }
        }
        let Some(backend_ids) = doc
            .pointer("/nodes/backendNodeId")
            .and_then(Value::as_array)
        else {
            continue;
        };
        if let (Some(node_names), Some(attrs_arr)) = (
            doc.pointer("/nodes/nodeName").and_then(Value::as_array),
            doc.pointer("/nodes/attributes").and_then(Value::as_array),
        ) {
            for (node_idx, name_val) in node_names.iter().enumerate() {
                let Some(tag) = resolve_snapshot_string(strings, Some(name_val)) else {
                    continue;
                };
                if !tag.eq_ignore_ascii_case("input") {
                    continue;
                }
                let Some(attrs) = attrs_arr.get(node_idx).and_then(Value::as_array) else {
                    continue;
                };
                let is_pw = attrs.as_chunks::<2>().0.iter().any(|pair| {
                    resolve_snapshot_string(strings, Some(&pair[0]))
                        .is_some_and(|k| k.eq_ignore_ascii_case("type"))
                        && resolve_snapshot_string(strings, Some(&pair[1]))
                            .is_some_and(|v| v.eq_ignore_ascii_case("password"))
                });
                if is_pw {
                    if let Some(backend_id) = backend_ids
                        .get(node_idx)
                        .and_then(Value::as_i64)
                        .filter(|id| *id > 0)
                    {
                        password_backend_ids.insert(backend_id);
                    }
                }
            }
        }
        let (ox, oy) = doc_origins[doc_idx];
        let (sx, sy) = scroll_offsets[doc_idx];
        if let (Some(node_indices), Some(bounds_arr)) = (
            doc.pointer("/layout/nodeIndex").and_then(Value::as_array),
            doc.pointer("/layout/bounds").and_then(Value::as_array),
        ) {
            for (ni_val, b_val) in node_indices.iter().zip(bounds_arr.iter()) {
                let Some(node_idx) = ni_val.as_u64().map(|n| n as usize) else {
                    continue;
                };
                let Some(backend_id) = backend_ids
                    .get(node_idx)
                    .and_then(Value::as_i64)
                    .filter(|id| *id > 0)
                else {
                    continue;
                };
                let Some([x, y, width, height]) = parse_rect_array(b_val) else {
                    continue;
                };
                bounds_by_backend_id.entry(backend_id).or_insert(AxRect {
                    x: ox + x - sx,
                    y: oy + y - sy,
                    width,
                    height,
                });
            }
        }
    }

    Some(DomSnapshotBounds {
        root_frame_id,
        child_frame_ids,
        bounds_by_backend_id,
        frame_origins_by_id,
        password_backend_ids,
    })
}

/// Returns `true` when any AX node in `nodes` represents an iframe container.
pub fn ax_nodes_contain_iframe(nodes: &[Value]) -> bool {
    nodes.iter().any(|node| {
        node.pointer("/role/value")
            .and_then(Value::as_str)
            .is_some_and(|r| {
                r.eq_ignore_ascii_case("iframe") || r.eq_ignore_ascii_case("iframepresentational")
            })
    })
}
