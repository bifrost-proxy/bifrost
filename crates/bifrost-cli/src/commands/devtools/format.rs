use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::cli::DevtoolsFormat;

use super::client_api::{DevtoolsCliError, DevtoolsResult};

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub fn parse_duration_ms(raw: &str, max_ms: u64) -> DevtoolsResult<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DevtoolsCliError::usage("duration cannot be empty"));
    }
    let (num_str, mult) = if let Some(s) = trimmed.strip_suffix("ms") {
        (s, 1u64)
    } else if let Some(s) = trimmed.strip_suffix('s') {
        (s, 1_000u64)
    } else if let Some(s) = trimmed.strip_suffix('m') {
        (s, 60_000u64)
    } else if let Some(s) = trimmed.strip_suffix('h') {
        (s, 3_600_000u64)
    } else {
        (trimmed, 1_000u64)
    };
    let n: u64 = num_str.trim().parse().map_err(|_| {
        DevtoolsCliError::usage(format!(
            "invalid duration '{raw}', expected formats like 500ms, 5s, 2m, 1h"
        ))
    })?;
    let ms = n.saturating_mul(mult);
    if ms == 0 {
        return Err(DevtoolsCliError::usage("duration must be greater than 0"));
    }
    if ms > max_ms {
        return Err(DevtoolsCliError::usage(format!(
            "duration '{raw}' exceeds maximum of {}ms",
            max_ms
        )));
    }
    Ok(ms)
}

pub fn parse_since_ms(raw: &str) -> DevtoolsResult<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DevtoolsCliError::usage("--since cannot be empty"));
    }
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        let num: u64 = trimmed
            .parse()
            .map_err(|_| DevtoolsCliError::usage(format!("invalid --since timestamp '{raw}'")))?;
        // Treat >= 1e12 as unix milliseconds, >= 1e9 as unix seconds, otherwise relative seconds.
        if num >= 1_000_000_000_000 {
            return Ok(num);
        }
        if num >= 1_000_000_000 {
            return Ok(num.saturating_mul(1_000));
        }
        return Ok(now_unix_ms().saturating_sub(num.saturating_mul(1_000)));
    }
    let rel_ms = parse_duration_ms(trimmed, 30 * 24 * 3_600_000)?;
    Ok(now_unix_ms().saturating_sub(rel_ms))
}

pub fn status_matches(status: Option<u16>, filter: &str) -> bool {
    let trimmed = filter.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    match trimmed.as_str() {
        "failed" | "error" => status.map(|s| s == 0 || s >= 400).unwrap_or(true),
        "2xx" => status.map(|s| (200..300).contains(&s)).unwrap_or(false),
        "3xx" => status.map(|s| (300..400).contains(&s)).unwrap_or(false),
        "4xx" => status.map(|s| (400..500).contains(&s)).unwrap_or(false),
        "5xx" => status.map(|s| (500..600).contains(&s)).unwrap_or(false),
        other => other
            .parse::<u16>()
            .map(|code| status == Some(code))
            .unwrap_or(false),
    }
}

pub fn normalize_storage_area(area: &str) -> DevtoolsResult<&'static str> {
    match area.trim().to_ascii_lowercase().as_str() {
        "cookie" | "cookies" => Ok("cookies"),
        "local" | "local_storage" | "localstorage" => Ok("local_storage"),
        "session" | "session_storage" | "sessionstorage" => Ok("session_storage"),
        "all" => Ok("all"),
        other => Err(DevtoolsCliError::usage(format!(
            "invalid storage area '{other}', expected cookies|local|session|all"
        ))),
    }
}

const SENSITIVE_KEY_PATTERNS: &[&str] = &[
    "token",
    "auth",
    "session",
    "secret",
    "jwt",
    "password",
    "passwd",
    "credential",
    "api_key",
    "apikey",
    "cookie",
    "bearer",
    "refresh",
    "access_key",
    "private_key",
    "sid",
];

pub fn is_sensitive_storage_key(area: &str, key: &str) -> bool {
    if area == "cookies" {
        return true;
    }
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEY_PATTERNS
        .iter()
        .any(|needle| lower.contains(needle))
}

pub fn mask_storage_value(value: &str) -> String {
    let char_len = value.chars().count();
    if char_len <= 6 {
        format!("<redacted len={char_len}>")
    } else {
        let prefix: String = value.chars().take(3).collect();
        let suffix: String = value
            .chars()
            .rev()
            .take(2)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("{prefix}...{suffix} <redacted len={char_len}>")
    }
}

pub fn truncate_str(value: &str, max_chars: usize) -> (String, bool) {
    let count = value.chars().count();
    if count <= max_chars {
        (value.to_string(), false)
    } else {
        let mut s: String = value.chars().take(max_chars).collect();
        s.push_str("...");
        (s, true)
    }
}

pub fn print_json(value: &Value, format: DevtoolsFormat) {
    match format {
        DevtoolsFormat::JsonPretty => {
            println!(
                "{}",
                serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
            );
        }
        DevtoolsFormat::Json | DevtoolsFormat::Ndjson | DevtoolsFormat::Text => {
            println!(
                "{}",
                serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
            );
        }
    }
}

pub fn print_error(err: &DevtoolsCliError, format: DevtoolsFormat) {
    match format {
        DevtoolsFormat::Json | DevtoolsFormat::JsonPretty | DevtoolsFormat::Ndjson => {
            print_json(&err.to_json_envelope(), format);
        }
        DevtoolsFormat::Text => {
            eprintln!("error [{}]: {}", err.payload.code, err.payload.message);
            if let Some(hint) = &err.payload.hint {
                eprintln!("hint: {hint}");
            }
            if let Some(candidates) = &err.payload.candidates {
                if let Some(arr) = candidates.as_array() {
                    eprintln!("candidates:");
                    for item in arr {
                        let pid = item["page_id"].as_str().unwrap_or("-");
                        let tab = item["tab_id"].as_str().unwrap_or("-");
                        let url = item["url"].as_str().unwrap_or("-");
                        eprintln!("  - {pid} (tab={tab}) {url}");
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DomTreeRenderOptions {
    pub max_depth: usize,
    pub max_nodes: usize,
    pub max_attr_chars: usize,
    pub include_text: bool,
}

#[derive(Debug, Clone)]
pub struct DomTreeRenderResult {
    pub lines: Vec<String>,
    pub json_root: Value,
    pub emitted_nodes: usize,
    pub truncated: bool,
}

pub fn find_dom_subtree<'a>(
    root: &'a Value,
    node_id: Option<u64>,
    selector: Option<&str>,
) -> Option<&'a Value> {
    if let Some(target_id) = node_id {
        return find_by_node_id(root, target_id);
    }
    if let Some(sel) = selector {
        let trimmed = sel.trim();
        if !trimmed.is_empty() {
            return find_by_simple_selector(root, trimmed);
        }
    }
    // Skip #document wrapper if <html> child exists
    if root.get("nodeName").and_then(|v| v.as_str()) == Some("#document") {
        if let Some(children) = root.get("children").and_then(|v| v.as_array()) {
            if let Some(html) = children.iter().find(|c| {
                c.get("localName")
                    .and_then(|v| v.as_str())
                    .map(|s| s.eq_ignore_ascii_case("html"))
                    .unwrap_or(false)
            }) {
                return Some(html);
            }
        }
    }
    Some(root)
}

fn find_by_node_id(node: &Value, target_id: u64) -> Option<&Value> {
    if node.get("nodeId").and_then(|v| v.as_u64()) == Some(target_id) {
        return Some(node);
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for child in children {
            if let Some(found) = find_by_node_id(child, target_id) {
                return Some(found);
            }
        }
    }
    None
}

fn node_attr<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    let attrs = node.get("attributes")?.as_array()?;
    let mut i = 0;
    while i + 1 < attrs.len() {
        if attrs[i]
            .as_str()
            .map(|k| k.eq_ignore_ascii_case(name))
            .unwrap_or(false)
        {
            return attrs[i + 1].as_str();
        }
        i += 2;
    }
    None
}

fn matches_simple_selector(node: &Value, selector: &str) -> bool {
    if node.get("nodeType").and_then(|v| v.as_u64()) != Some(1) {
        return false;
    }
    if let Some(id) = selector.strip_prefix('#') {
        return node_attr(node, "id") == Some(id);
    }
    if let Some(cls) = selector.strip_prefix('.') {
        return node_attr(node, "class")
            .map(|c| c.split_whitespace().any(|item| item == cls))
            .unwrap_or(false);
    }
    let local = node.get("localName").and_then(|v| v.as_str()).unwrap_or("");
    if let Some((tag, cls)) = selector.split_once('.') {
        return (tag.is_empty() || local.eq_ignore_ascii_case(tag))
            && node_attr(node, "class")
                .map(|c| c.split_whitespace().any(|item| item == cls))
                .unwrap_or(false);
    }
    if let Some((tag, id)) = selector.split_once('#') {
        return (tag.is_empty() || local.eq_ignore_ascii_case(tag))
            && node_attr(node, "id") == Some(id);
    }
    local.eq_ignore_ascii_case(selector)
}

fn find_by_simple_selector<'a>(node: &'a Value, selector: &str) -> Option<&'a Value> {
    if matches_simple_selector(node, selector) {
        return Some(node);
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for child in children {
            if let Some(found) = find_by_simple_selector(child, selector) {
                return Some(found);
            }
        }
    }
    None
}

pub fn render_dom_tree(root: &Value, opts: &DomTreeRenderOptions) -> DomTreeRenderResult {
    let mut lines = Vec::new();
    let mut emitted = 0usize;
    let mut truncated = false;
    let json_root = render_dom_node(root, 0, opts, &mut lines, &mut emitted, &mut truncated);
    DomTreeRenderResult {
        lines,
        json_root,
        emitted_nodes: emitted,
        truncated,
    }
}

fn render_dom_node(
    node: &Value,
    depth: usize,
    opts: &DomTreeRenderOptions,
    lines: &mut Vec<String>,
    emitted: &mut usize,
    truncated: &mut bool,
) -> Value {
    if *emitted >= opts.max_nodes {
        *truncated = true;
        return Value::Null;
    }
    let node_type = node.get("nodeType").and_then(|v| v.as_u64()).unwrap_or(0);
    let node_id = node.get("nodeId").and_then(|v| v.as_u64()).unwrap_or(0);
    let indent = "  ".repeat(depth);

    if node_type == 3 {
        let text = node
            .get("nodeValue")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if text.is_empty() || !opts.include_text {
            return Value::Null;
        }
        *emitted += 1;
        let (preview, _) = truncate_str(text, opts.max_attr_chars);
        lines.push(format!("{indent}[{node_id}] \"{preview}\""));
        return json!({ "node_id": node_id, "type": "text", "text": preview });
    }
    if node_type == 8 {
        return Value::Null;
    }

    *emitted += 1;
    let tag = node
        .get("localName")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| node.get("nodeName").and_then(|v| v.as_str()))
        .unwrap_or("node");

    let mut attrs_str = String::new();
    let mut attrs_json = serde_json::Map::new();
    if let Some(attrs) = node.get("attributes").and_then(|v| v.as_array()) {
        let mut i = 0;
        while i + 1 < attrs.len() {
            if let (Some(k), Some(v)) = (attrs[i].as_str(), attrs[i + 1].as_str()) {
                let (val_preview, _) = truncate_str(v, opts.max_attr_chars);
                attrs_str.push_str(&format!(" {k}=\"{val_preview}\""));
                attrs_json.insert(k.to_string(), Value::String(val_preview));
            }
            i += 2;
        }
    }

    let raw_children = node
        .get("children")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let visible_children: Vec<&Value> = raw_children
        .iter()
        .filter(|c| {
            let ct = c.get("nodeType").and_then(|v| v.as_u64()).unwrap_or(0);
            if ct == 8 {
                return false;
            }
            if ct == 3 {
                return opts.include_text
                    && !c
                        .get("nodeValue")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .is_empty();
            }
            true
        })
        .collect();

    if depth >= opts.max_depth && !visible_children.is_empty() {
        *truncated = true;
        lines.push(format!(
            "{indent}[{node_id}] <{tag}{attrs_str}> ... ({} children)",
            visible_children.len()
        ));
        return json!({
            "node_id": node_id,
            "tag": tag,
            "attributes": attrs_json,
            "child_count": visible_children.len(),
            "truncated": true,
        });
    }

    lines.push(format!("{indent}[{node_id}] <{tag}{attrs_str}>"));
    let mut rendered_children = Vec::new();
    for child in visible_children {
        if *emitted >= opts.max_nodes {
            *truncated = true;
            break;
        }
        let child_json = render_dom_node(child, depth + 1, opts, lines, emitted, truncated);
        if !child_json.is_null() {
            rendered_children.push(child_json);
        }
    }

    let mut obj = serde_json::Map::new();
    obj.insert("node_id".to_string(), json!(node_id));
    obj.insert("tag".to_string(), json!(tag));
    if !attrs_json.is_empty() {
        obj.insert("attributes".to_string(), Value::Object(attrs_json));
    }
    if !rendered_children.is_empty() {
        obj.insert("children".to_string(), Value::Array(rendered_children));
    }
    Value::Object(obj)
}

pub fn format_duration_brief(dur: Duration) -> String {
    let ms = dur.as_millis();
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1_000.0)
    }
}
