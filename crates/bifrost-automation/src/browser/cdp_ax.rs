use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::ax::{AxElement, AxSnapshot};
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

pub fn collect_child_frame_ids(frame_tree_response: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(root) = frame_tree_response.get("frameTree") {
        collect_child_frames_recursive(root, true, &mut seen, &mut out);
    }
    out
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
    let mut depth_by_id: HashMap<String, usize> = HashMap::new();
    let mut parent_by_id: HashMap<&str, &str> = HashMap::new();
    let mut node_by_id: HashMap<&str, &Value> = HashMap::with_capacity(nodes.len());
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
        let name = ax_value_str(node, "name");
        let value = ax_value_str(node, "value");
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
        if elements.len() >= max_nodes {
            omitted = omitted.saturating_add(1);
            continue;
        }
        elements.push(AxElement {
            index: start_index + elements.len(),
            depth: *depth_by_id.get(node_id).unwrap_or(&0),
            role,
            subrole: ax_prop_str(node, "roledescription").or_else(|| ax_value_str(node, "subrole")),
            name,
            value,
            placeholder,
            description: ax_value_str(node, "description"),
            focused,
            disabled,
            selected,
            expanded,
            selected_text: ax_prop_str(node, "selectedText"),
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
