use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl AxRect {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxElement {
    /// Stable index within the latest snapshot (1-based, matching Codex `element_index`).
    pub index: usize,
    pub depth: usize,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<AxRect>,
    /// Backend-specific identifier (e.g. CDP `backendDOMNodeId` or macOS AX path).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_id: Option<String>,
    /// Optional iframe / sub-frame identifier for cross-frame browser elements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<String>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl AxElement {
    /// Compact deterministic signature used for diffing consecutive AX snapshots.
    pub fn render_line(&self) -> String {
        let indent = "  ".repeat(self.depth.min(8));
        let mut parts = vec![format!("[{}] {}", self.index, self.role)];
        if let Some(name) = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("\"{}\"", truncate_inline(name, 120)));
        }
        if let Some(value) = self
            .value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!("value=\"{}\"", truncate_inline(value, 120)));
        }
        if let Some(placeholder) = self
            .placeholder
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(format!(
                "placeholder=\"{}\"",
                truncate_inline(placeholder, 60)
            ));
        }
        if self.focused {
            parts.push("focused".to_string());
        }
        if self.disabled {
            parts.push("disabled".to_string());
        }
        if self.selected {
            parts.push("selected".to_string());
        }
        if let Some(expanded) = self.expanded {
            parts.push(if expanded { "expanded" } else { "collapsed" }.to_string());
        }
        if let Some(frame_id) = self.frame_id.as_deref().filter(|s| !s.is_empty()) {
            parts.push(format!("frame={frame_id}"));
        }
        if !self.actions.is_empty() {
            parts.push(format!("actions=[{}]", self.actions.join(",")));
        }
        format!("{indent}{}", parts.join(" "))
    }

    fn diff_key(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.role,
            self.backend_id.as_deref().unwrap_or(""),
            self.name.as_deref().unwrap_or(""),
            self.depth,
            self.frame_id.as_deref().unwrap_or("")
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AxSnapshot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_element: Option<usize>,
    pub elements: Vec<AxElement>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_nodes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds_omitted: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_frames: Vec<String>,
}

impl AxSnapshot {
    pub fn find_by_index(&self, index: usize) -> Option<&AxElement> {
        self.elements.iter().find(|el| el.index == index)
    }

    /// Returns a filtered view preserving original 1-based `index` values so callers
    /// can still pass `element_index` to follow-up actions.
    pub fn filter_query(&self, query: &str) -> AxSnapshot {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.clone();
        }
        let elements = self
            .elements
            .iter()
            .filter(|el| {
                el.role.to_ascii_lowercase().contains(&needle)
                    || el
                        .subrole
                        .as_deref()
                        .map(|s| s.to_ascii_lowercase().contains(&needle))
                        .unwrap_or(false)
                    || el
                        .name
                        .as_deref()
                        .map(|s| s.to_ascii_lowercase().contains(&needle))
                        .unwrap_or(false)
                    || el
                        .value
                        .as_deref()
                        .map(|s| s.to_ascii_lowercase().contains(&needle))
                        .unwrap_or(false)
                    || el
                        .placeholder
                        .as_deref()
                        .map(|s| s.to_ascii_lowercase().contains(&needle))
                        .unwrap_or(false)
                    || el
                        .description
                        .as_deref()
                        .map(|s| s.to_ascii_lowercase().contains(&needle))
                        .unwrap_or(false)
            })
            .cloned()
            .collect();
        AxSnapshot {
            title: self.title.clone(),
            url: self.url.clone(),
            app: self.app.clone(),
            focused_element: self.focused_element,
            elements,
            truncated: self.truncated,
            truncated_reason: self.truncated_reason.clone(),
            omitted_nodes: self.omitted_nodes,
            bounds_omitted: self.bounds_omitted,
            skipped_frames: self.skipped_frames.clone(),
        }
    }

    pub fn render_full(&self) -> String {
        let mut lines = Vec::with_capacity(self.elements.len() + 3);
        if let Some(app) = self.app.as_deref().filter(|s| !s.is_empty()) {
            lines.push(format!("App: {app}"));
        }
        if let Some(title) = self.title.as_deref().filter(|s| !s.is_empty()) {
            lines.push(format!("Title: {title}"));
        }
        if let Some(url) = self.url.as_deref().filter(|s| !s.is_empty()) {
            lines.push(format!("URL: {url}"));
        }
        if self.elements.is_empty() {
            lines.push("(no accessible elements)".to_string());
        } else {
            for el in &self.elements {
                lines.push(el.render_line());
            }
        }
        lines.join("\n")
    }

    /// Renders a compact diff against `previous` when the page/app context matches,
    /// falling back to `render_full()` when context changed or diff would not save space.
    pub fn render_diff(&self, previous: Option<&AxSnapshot>) -> (String, bool) {
        let Some(prev) = previous else {
            return (self.render_full(), false);
        };
        if prev.url != self.url || prev.app != self.app {
            return (self.render_full(), false);
        }

        let prev_map: BTreeMap<String, String> = prev
            .elements
            .iter()
            .map(|e| (e.diff_key(), e.render_line()))
            .collect();
        let curr_map: BTreeMap<String, String> = self
            .elements
            .iter()
            .map(|e| (e.diff_key(), e.render_line()))
            .collect();

        let mut removed = Vec::new();
        let mut added_or_changed = Vec::new();

        for (k, line) in &prev_map {
            if !curr_map.contains_key(k) {
                removed.push(format!("- {line}"));
            }
        }
        for (k, line) in &curr_map {
            match prev_map.get(k) {
                None => added_or_changed.push(format!("+ {line}")),
                Some(old_line) if old_line != line => {
                    added_or_changed.push(format!("~ {line}"));
                }
                _ => {}
            }
        }

        if removed.is_empty() && added_or_changed.is_empty() && prev.title == self.title {
            return ("(no accessibility tree changes)".to_string(), true);
        }

        let changed_count = removed.len() + added_or_changed.len();
        if !self.elements.is_empty() && changed_count * 2 > self.elements.len() {
            return (self.render_full(), false);
        }

        let mut out = Vec::with_capacity(changed_count + 4);
        out.push("AX Diff:".to_string());
        if prev.title != self.title {
            if let Some(title) = self.title.as_deref() {
                out.push(format!("Title: {title}"));
            }
        }
        out.extend(removed);
        out.extend(added_or_changed);
        (out.join("\n"), true)
    }
}

pub fn truncate_inline(input: &str, max_chars: usize) -> String {
    let cleaned = input.replace(['\r', '\n', '\t'], " ");
    let mut chars = cleaned.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_el(index: usize, role: &str, name: &str, value: Option<&str>) -> AxElement {
        AxElement {
            index,
            depth: 1,
            role: role.to_string(),
            subrole: None,
            name: Some(name.to_string()),
            value: value.map(str::to_string),
            placeholder: None,
            description: None,
            focused: false,
            disabled: false,
            selected: false,
            expanded: None,
            selected_text: None,
            actions: vec!["press".to_string()],
            bounds: Some(AxRect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 40.0,
            }),
            backend_id: Some(format!("node-{index}")),
            frame_id: None,
        }
    }

    #[test]
    fn render_full_and_find_by_index() {
        let mut el = sample_el(1, "button", "Submit\nNow", Some("ok"));
        el.focused = true;
        el.selected = true;
        el.expanded = Some(true);
        el.placeholder = Some("click me".to_string());
        el.frame_id = Some("frame-1".to_string());
        let snap = AxSnapshot {
            title: Some("Demo".to_string()),
            url: Some("https://example.com".to_string()),
            app: None,
            focused_element: Some(1),
            elements: vec![el],
            ..Default::default()
        };
        let rendered = snap.render_full();
        assert!(rendered.contains("Title: Demo"));
        assert!(rendered.contains("URL: https://example.com"));
        assert!(rendered.contains("placeholder=\"click me\""));
        assert!(rendered.contains("focused"));
        assert!(rendered.contains("selected"));
        assert!(rendered.contains("expanded"));
        assert!(rendered.contains("frame=frame-1"));
        let found = snap.find_by_index(1).expect("element 1");
        assert_eq!(found.bounds.as_ref().unwrap().center(), (60.0, 40.0));
        assert!(snap.find_by_index(99).is_none());

        let filtered = snap.filter_query("submit");
        assert_eq!(filtered.elements.len(), 1);
        assert_eq!(filtered.elements[0].index, 1);
        assert!(snap.filter_query("nonexistent").elements.is_empty());
    }

    #[test]
    fn render_diff_handles_unchanged_small_change_and_context_switch() {
        let prev = AxSnapshot {
            title: Some("Home".to_string()),
            url: Some("https://example.com".to_string()),
            app: None,
            focused_element: None,
            elements: vec![
                sample_el(1, "textbox", "Search", Some("")),
                sample_el(2, "button", "Go", None),
                sample_el(3, "link", "Docs", None),
                sample_el(4, "link", "Pricing", None),
            ],
            ..Default::default()
        };
        let (unchanged, is_diff) = prev.render_diff(Some(&prev));
        assert!(is_diff);
        assert!(unchanged.contains("no accessibility tree changes"));

        let mut curr = prev.clone();
        curr.elements[0].value = Some("bifrost".to_string());
        let (diff, is_diff) = curr.render_diff(Some(&prev));
        assert!(is_diff);
        assert!(diff.contains("~   [1] textbox \"Search\" value=\"bifrost\""));

        let mut switched = curr.clone();
        switched.url = Some("https://other.example.com".to_string());
        let (full, is_diff) = switched.render_diff(Some(&prev));
        assert!(!is_diff);
        assert!(full.contains("URL: https://other.example.com"));
    }

    #[test]
    fn truncate_inline_clips_long_strings() {
        let long = "a".repeat(200);
        let out = truncate_inline(&long, 10);
        assert_eq!(out, "aaaaaaaaaa...");
    }
}
