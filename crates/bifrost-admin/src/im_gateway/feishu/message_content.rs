//! Shared by receive_v1, GET /messages/:id and SQLite reference recovery.
use super::*;
use crate::im_gateway::types::ImFileMediaKind;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Default)]
pub(super) struct Parsed {
    pub text: String,
    pub images: Vec<ImImageAttachment>,
    pub files: Vec<ImFileAttachment>,
}

pub(super) fn decode_content(content: &Value) -> Value {
    match content {
        Value::Null => serde_json::json!({}),
        Value::String(s) if s.trim().is_empty() => serde_json::json!({}),
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| content.clone()),
        _ => content.clone(),
    }
}

pub(super) fn field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn locale(body: &Value) -> &Value {
    ["zh_cn", "en_us", "ja_jp"]
        .iter()
        .find_map(|k| body.get(k).filter(|v| !v.is_null()))
        .or_else(|| {
            body.as_object()?
                .iter()
                .find(|(k, v)| k.len() == 5 && k.as_bytes()[2] == b'_' && v.is_object())
                .map(|(_, v)| v)
        })
        .unwrap_or(body)
}

pub(super) fn scalar(body: &Value) -> String {
    match body {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Array(items) => items
            .iter()
            .map(scalar)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(_) => ["text", "name", "title", "content"]
            .iter()
            .find_map(|key| field(body, key))
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    }
}

fn describe(label: &str, body: &Value, keys: &[&str]) -> String {
    let mut parts = vec![format!("[{label}]")];
    for key in keys {
        let value = scalar(&body[*key]);
        if !value.is_empty() && !parts.contains(&value) {
            parts.push(value);
        }
    }
    if let Some(s) = body.as_str().filter(|s| !s.trim().is_empty()) {
        parts.push(s.trim().to_owned());
    }
    parts.join(" ")
}

fn system_message(body: &Value) -> String {
    static SLOT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\w+)\}").unwrap());
    let template = field(body, "template")
        .or_else(|| field(body, "text"))
        .unwrap_or_default();
    let rendered = SLOT.replace_all(template, |m: &regex::Captures<'_>| {
        let value = match &m[1] {
            "from_user" | "to_chatters" | "divider_text" => {
                let value = &body[&m[1]];
                let localized = scalar(locale(&value["i18n_text"]));
                if localized.is_empty() {
                    scalar(value)
                } else {
                    localized
                }
            }
            _ => String::new(),
        };
        if value.is_empty() {
            m[0].to_owned()
        } else {
            value
        }
    });
    format!("[系统消息] {rendered}").trim_end().to_owned()
}

static MD_AT_TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<at\s+([^>]+)>([^<]*)</at>"#).unwrap());
static MD_AT_ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([a-zA-Z_][a-zA-Z0-9_-]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#).unwrap()
});
static MD_IMG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\((img_[a-zA-Z0-9_-]+)\)").unwrap());

fn normalize_markdown_mentions(text: &str, mentions: &[ImMention]) -> String {
    if !text.contains("<at") {
        return text.to_owned();
    }
    MD_AT_TAG
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let attrs = &caps[1];
            let inner = caps[2].trim();
            let mut id: Option<&str> = None;
            let mut mention_key: Option<&str> = None;
            let mut user_name: Option<&str> = None;
            for attr in MD_AT_ATTR.captures_iter(attrs) {
                let key = &attr[1];
                let val = attr
                    .get(2)
                    .or_else(|| attr.get(3))
                    .or_else(|| attr.get(4))
                    .map(|m| m.as_str().trim())
                    .filter(|v| !v.is_empty());
                let Some(val) = val else {
                    continue;
                };
                match key {
                    "id" | "user_id" | "open_id" if id.is_none() => id = Some(val),
                    "mention_key" if mention_key.is_none() => mention_key = Some(val),
                    "user_name" | "name" if user_name.is_none() => user_name = Some(val),
                    _ => {}
                }
            }
            if let Some(matched) = id
                .and_then(|target| {
                    mentions.iter().find(|item| {
                        !item.key.trim().is_empty()
                            && (item.open_id.as_deref() == Some(target) || item.key == target)
                    })
                })
                .or_else(|| {
                    mention_key.and_then(|target| {
                        mentions
                            .iter()
                            .find(|item| !item.key.trim().is_empty() && item.key == target)
                    })
                })
                .or_else(|| {
                    let name = if !inner.is_empty() {
                        Some(inner)
                    } else {
                        user_name
                    };
                    name.and_then(|target| {
                        mentions.iter().find(|item| {
                            !item.key.trim().is_empty()
                                && item.name.as_deref() == Some(target)
                                && (id.is_none() || item.open_id.is_none())
                        })
                    })
                })
            {
                return matched.key.clone();
            }
            if let Some(target_id) = id {
                let display = if !inner.is_empty() {
                    inner
                } else {
                    user_name.unwrap_or_default()
                };
                return format!("<at id={target_id}>{display}</at>");
            }
            if let Some(key) = mention_key {
                return key.to_owned();
            }
            caps[0].to_owned()
        })
        .into_owned()
}

fn rich_text(value: &Value, mentions: &[ImMention]) -> String {
    match value {
        Value::Array(items) => {
            let rows = items.iter().any(Value::is_array);
            items
                .iter()
                .map(|item| rich_text(item, mentions))
                .collect::<Vec<_>>()
                .join(if rows { "\n" } else { "" })
        }
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            let text = value["text"].as_str().unwrap_or_default();
            match field(value, "tag").unwrap_or_default() {
                "a" => match field(value, "href") {
                    Some(url) if !text.is_empty() && text != url => format!("[{text}]({url})"),
                    Some(url) => url.to_owned(),
                    None => text.to_owned(),
                },
                "at" => rich_text_mention_placeholder(map, mentions)
                    .or_else(|| field(value, "user_name"))
                    .or_else(|| field(value, "user_id"))
                    .unwrap_or("@")
                    .to_owned(),
                "md" => normalize_markdown_mentions(text, mentions),
                "br" => "\n".into(),
                "hr" => "\n---\n".into(),
                "emotion" => format!("[表情:{}]", field(value, "emoji_type").unwrap_or("表情")),
                "code_block" => format!(
                    "```{}\n{text}\n```",
                    field(value, "language")
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                ),
                _ if !text.is_empty() => text.to_owned(),
                _ => {
                    let mut body = rich_text(&value["content_v2"], mentions);
                    if body.trim().is_empty() {
                        body = rich_text(&value["content"], mentions);
                    }
                    if let Some(title) = field(value, "title") {
                        format!("{title}\n{body}")
                    } else {
                        body
                    }
                }
            }
        }
        _ => String::new(),
    }
}

pub(super) fn extract_feishu_message_text(value: &Value, mentions: &[ImMention]) -> String {
    rich_text(locale(value), mentions).trim().to_owned()
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

impl Parsed {
    fn image(&mut self, key: &str) {
        if valid_key(key) && !self.images.iter().any(|i| i.file_key == key) {
            self.images.push(ImImageAttachment {
                file_key: key.to_owned(),
                ..Default::default()
            });
        }
    }
    fn resources(&mut self, kind: &str, body: &Value) {
        if let Some(items) = body.as_array() {
            for item in items {
                self.resources(kind, item);
            }
            return;
        }
        if let Some(key) = field(body, "image_key") {
            self.image(key);
        }
        let tag = field(body, "tag").unwrap_or(kind);
        if matches!(tag, "media" | "video" | "audio" | "file") {
            if let Some(key) = field(body, "file_key")
                .filter(|k| valid_key(k) && !self.files.iter().any(|f| f.file_key == *k))
            {
                self.files.push(ImFileAttachment {
                    file_key: key.to_owned(),
                    name: field(body, "file_name")
                        .or_else(|| field(body, "name"))
                        .map(str::to_owned),
                    mime_type: field(body, "mime_type")
                        .or_else(|| field(body, "mimeType"))
                        .map(str::to_owned),
                    size_bytes: ["file_size", "size", "size_bytes"]
                        .iter()
                        .find_map(|k| json_u64_from_string_or_number(&body[*k])),
                    media_kind: match tag {
                        "audio" => ImFileMediaKind::Voice,
                        "media" | "video" => ImFileMediaKind::Video,
                        _ => ImFileMediaKind::File,
                    },
                    duration_ms: json_u64_from_string_or_number(&body["duration"]),
                    ..Default::default()
                });
            }
        }
        if tag == "md" {
            for m in MD_IMG.captures_iter(field(body, "text").unwrap_or_default()) {
                self.image(&m[1]);
            }
        }
        if kind == "post" {
            for key in ["content_v2", "content", "children"] {
                if let Some(child) = body.get(key) {
                    self.resources(kind, child);
                }
            }
        }
    }
}

pub(in crate::im_gateway) fn parse_feishu_message_attachments(
    kind: &str,
    body: &Value,
) -> (Vec<ImImageAttachment>, Vec<ImFileAttachment>) {
    let mut out = Parsed::default();
    if kind == "merge_forward" {
        if let Some(children) = body["_bifrost_merge_forward_items"].as_array() {
            for child in children {
                let kind = field(child, "msg_type").unwrap_or_default();
                if kind != "merge_forward" && child["deleted"] != true {
                    let source = field(child, "message_id").map(str::to_owned);
                    let mut part = Parsed::default();
                    part.collect(kind, &child["content"]);
                    for mut file in part.files {
                        file.source_message_id = source.clone();
                        if !out
                            .files
                            .iter()
                            .any(|f| f.file_key == file.file_key && f.source_message_id == source)
                        {
                            out.files.push(file);
                        }
                    }
                    for mut image in part.images {
                        image.source_message_id = source.clone();
                        if !out
                            .images
                            .iter()
                            .any(|i| i.file_key == image.file_key && i.source_message_id == source)
                        {
                            out.images.push(image);
                        }
                    }
                }
            }
        }
    } else {
        out.collect(kind, body);
    }
    (out.images, out.files)
}

fn is_skipped_card_tag(tag: &str) -> bool {
    matches!(
        tag,
        "button"
            | "action"
            | "select_static"
            | "multi_select_static"
            | "select_person"
            | "multi_select_person"
            | "select_img"
            | "overflow"
            | "date_picker"
            | "picker_time"
            | "picker_datetime"
    )
}

fn parse_card_user_dsl(card: &Value) -> Option<Value> {
    match card.get("user_dsl")? {
        Value::Object(_) => Some(card["user_dsl"].clone()),
        Value::String(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            serde_json::from_str::<Value>(trimmed)
                .ok()
                .filter(Value::is_object)
        }
        _ => None,
    }
}

fn card_mention_placeholder<'a>(
    node: &serde_json::Map<String, Value>,
    mentions: &'a [ImMention],
) -> Option<&'a str> {
    rich_text_mention_placeholder(node, mentions).or_else(|| {
        let key_or_id = node
            .get("mention_key")
            .or_else(|| node.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())?;
        mentions
            .iter()
            .find(|mention| {
                !mention.key.trim().is_empty()
                    && (mention.key == key_or_id || mention.open_id.as_deref() == Some(key_or_id))
            })
            .map(|mention| mention.key.as_str())
    })
}

fn collect_card_node_text(
    value: &Value,
    current_field: Option<&str>,
    mentions: &[ImMention],
    parts: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            let tag = field(value, "tag").unwrap_or_default();
            if is_skipped_card_tag(tag) {
                return;
            }
            if tag == "hr" {
                if !parts.is_empty() && parts.last().map(String::as_str) != Some("---") {
                    parts.push("---".to_owned());
                }
                return;
            }
            if tag == "a" && (value["text"].is_string() || value["href"].is_string()) {
                let link = extract_feishu_message_text(value, mentions);
                if !link.is_empty() && parts.last() != Some(&link) {
                    parts.push(link);
                }
                return;
            }
            if tag == "table" {
                if let (Some(columns), Some(rows)) =
                    (value["columns"].as_array(), value["rows"].as_array())
                {
                    for row in rows {
                        let cells = columns
                            .iter()
                            .filter_map(|col| {
                                let name = field(col, "name")?;
                                let normalized =
                                    normalize_markdown_mentions(&scalar(&row[name]), mentions);
                                let text = normalized.trim();
                                let label = field(col, "display_name").unwrap_or(name);
                                (!text.is_empty()).then(|| format!("{label}={text}"))
                            })
                            .collect::<Vec<_>>();
                        if !cells.is_empty() {
                            parts.push(cells.join(" | "));
                        }
                    }
                }
                return;
            }
            if matches!(tag, "img" | "image")
                || (current_field == Some("img_list")
                    && (field(value, "img_key").is_some() || field(value, "image_key").is_some()))
            {
                parts.push("[卡片图片]".to_owned());
            }
            if tag == "at" {
                if let Some(user) = card_mention_placeholder(map, mentions)
                    .or_else(|| field(value, "user_name"))
                    .or_else(|| field(value, "user_id"))
                    .or_else(|| field(value, "open_id"))
                    .or_else(|| field(value, "id"))
                {
                    parts.push(user.to_owned());
                }
                return;
            }
            // Walk only display containers. Callback payloads, behaviour,
            // configuration, URLs and template variables are not text.
            for key in [
                "header",
                "title",
                "subtitle",
                "body",
                "elements",
                "columns",
                "text_tag_list",
                "i18n_text_tag_list",
                "img_list",
                "fields",
                "rows",
                "summary",
                "content",
                "text",
                "alt",
                "i18n_elements",
                "i18n_content",
                "i18n_text",
                "i18n",
            ] {
                if let Some(child) = map.get(key) {
                    if key == "i18n" || key.starts_with("i18n_") {
                        let localized_field = match key {
                            "i18n_elements" | "i18n_text_tag_list" => "elements",
                            _ => "content",
                        };
                        collect_card_node_text(
                            locale(child),
                            Some(localized_field),
                            mentions,
                            parts,
                        );
                    } else {
                        collect_card_node_text(child, Some(key), mentions, parts);
                    }
                }
            }
            if tag == "div" {
                if let Some(extra) = map.get("extra") {
                    collect_card_node_text(extra, Some("extra"), mentions, parts);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_card_node_text(item, current_field, mentions, parts);
            }
        }
        Value::String(text)
            if matches!(
                current_field,
                Some("content" | "text" | "title" | "summary" | "subtitle" | "alt")
            ) =>
        {
            let normalized = normalize_markdown_mentions(text, mentions);
            let text = normalized.trim();
            if !text.is_empty() && parts.last().is_none_or(|last| last != text) {
                parts.push(text.to_owned());
            }
        }
        _ => {}
    }
}

fn extract_card_node_text(card: &Value, mentions: &[ImMention]) -> String {
    const MAX_CARD_TEXT_CHARS: usize = 16_000;
    let mut parts = Vec::new();
    collect_card_node_text(card, None, mentions, &mut parts);
    while parts.last().map(String::as_str) == Some("---") {
        parts.pop();
    }
    bifrost_core::text::truncate_chars(&parts.join("\n"), MAX_CARD_TEXT_CHARS)
}

fn card_node_has_effective_content(card: &Value) -> bool {
    if !extract_card_node_text(card, &[]).is_empty() {
        return true;
    }
    let mut probe = Parsed::default();
    probe.collect_card_resources(card);
    !probe.images.is_empty()
}

fn select_card_source<'a>(card: &'a Value) -> std::borrow::Cow<'a, Value> {
    if let Some(dsl) = parse_card_user_dsl(card) {
        if card_node_has_effective_content(&dsl) {
            return std::borrow::Cow::Owned(dsl);
        }
    }
    std::borrow::Cow::Borrowed(card)
}

pub(super) fn extract_card_text_with_mentions(card: &Value, mentions: &[ImMention]) -> String {
    let source = select_card_source(card);
    extract_card_node_text(&source, mentions)
}

pub(super) fn extract_card_text(card: &Value) -> String {
    extract_card_text_with_mentions(card, &[])
}

fn is_downgrade_card_node(card: &Value) -> bool {
    let text = extract_card_node_text(card, &[]);
    if text.is_empty() {
        return false;
    }
    let mut has_upgrade_hint = false;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line == "[卡片图片]" {
            continue;
        }
        if line.contains("请升级至最新版本客户端")
            || line
                .to_ascii_lowercase()
                .contains("please upgrade to the latest version")
        {
            has_upgrade_hint = true;
            continue;
        }
        return false;
    }
    has_upgrade_hint
}

pub(super) fn is_downgrade_placeholder_card(card: &Value) -> bool {
    match select_card_source(card) {
        std::borrow::Cow::Owned(_) => false,
        std::borrow::Cow::Borrowed(root) => is_downgrade_card_node(root),
    }
}

impl Parsed {
    fn collect_markdown_images(&mut self, text: &str) {
        for m in MD_IMG.captures_iter(text) {
            self.image(&m[1]);
        }
    }

    fn collect_table_cell_images(&mut self, cell: &Value) {
        match cell {
            Value::String(s) => self.collect_markdown_images(s),
            Value::Array(items) => {
                for item in items {
                    self.collect_table_cell_images(item);
                }
            }
            Value::Object(_) => {
                if let Some(key) = field(cell, "img_key").or_else(|| field(cell, "image_key")) {
                    self.image(key);
                }
                for key in ["content", "text"] {
                    if let Some(text) = field(cell, key) {
                        self.collect_markdown_images(text);
                    }
                }
            }
            _ => {}
        }
    }

    fn collect_card_resources(&mut self, value: &Value) {
        match value {
            Value::Array(items) => {
                for item in items {
                    self.collect_card_resources(item);
                }
            }
            Value::Object(map) => {
                let tag = field(value, "tag").unwrap_or_default();
                if is_skipped_card_tag(tag) {
                    return;
                }
                if matches!(tag, "img" | "image") {
                    if let Some(key) = field(value, "img_key").or_else(|| field(value, "image_key"))
                    {
                        self.image(key);
                    }
                }
                if matches!(tag, "markdown" | "lark_md" | "md") {
                    for key in ["content", "text"] {
                        if let Some(text) = field(value, key) {
                            self.collect_markdown_images(text);
                        }
                    }
                    for key in ["i18n_content", "i18n_text", "i18n"] {
                        if let Some(child) = map.get(key) {
                            if let Some(text) = locale(child).as_str() {
                                self.collect_markdown_images(text);
                            }
                        }
                    }
                }
                if tag == "table" {
                    if let (Some(columns), Some(rows)) =
                        (value["columns"].as_array(), value["rows"].as_array())
                    {
                        for row in rows {
                            for col in columns {
                                let Some(name) = field(col, "name") else {
                                    continue;
                                };
                                self.collect_table_cell_images(&row[name]);
                            }
                        }
                    }
                    return;
                }
                if let Some(items) = map.get("img_list").and_then(Value::as_array) {
                    for item in items {
                        if let Some(key) =
                            field(item, "img_key").or_else(|| field(item, "image_key"))
                        {
                            self.image(key);
                        }
                    }
                }
                for key in [
                    "header",
                    "body",
                    "elements",
                    "columns",
                    "fields",
                    "text",
                    "i18n_elements",
                ] {
                    if let Some(child) = map.get(key) {
                        if key == "i18n_elements" {
                            self.collect_card_resources(locale(child));
                        } else {
                            self.collect_card_resources(child);
                        }
                    }
                }
                if tag == "div" {
                    if let Some(extra) = map.get("extra") {
                        self.collect_card_resources(extra);
                    }
                }
            }
            _ => {}
        }
    }

    fn collect(&mut self, kind: &str, body: &Value) {
        match kind {
            "image" | "media" | "video" | "audio" | "file" => self.resources(kind, body),
            "post" => self.resources(kind, locale(body)),
            "todo" => self.resources("post", locale(&body["summary"])),
            "interactive" | "card" => match select_card_source(body) {
                std::borrow::Cow::Owned(dsl) => self.collect_card_resources(&dsl),
                std::borrow::Cow::Borrowed(root) if !is_downgrade_card_node(root) => {
                    self.collect_card_resources(root);
                }
                std::borrow::Cow::Borrowed(_) => {}
            },
            _ => (),
        }
    }
}

fn format_feishu_duration_ms(duration_ms: u64) -> String {
    if duration_ms < 1000 {
        format!("{duration_ms}ms")
    } else if duration_ms.is_multiple_of(1000) {
        format!("{}s", duration_ms / 1000)
    } else {
        format!("{:.1}s", duration_ms as f64 / 1000.0)
    }
}

pub(super) fn format_feishu_timestamp_ms(ts_ms: u64) -> String {
    let Ok(ms) = i64::try_from(ts_ms) else {
        return ts_ms.to_string();
    };
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| ts_ms.to_string())
}

pub(super) fn parse_message(kind: &str, body: &Value, mentions: &[ImMention]) -> Parsed {
    if matches!(kind, "interactive" | "card") {
        let source = select_card_source(body);
        let mut out = Parsed::default();
        let skip_resources =
            matches!(source, std::borrow::Cow::Borrowed(root) if is_downgrade_card_node(root));
        if !skip_resources {
            out.collect_card_resources(&source);
        }
        let visible = extract_card_node_text(&source, mentions);
        let mut text = if visible.is_empty() {
            field(body, "card_id")
                .map(|id| format!("[飞书卡片] card_id={id}"))
                .unwrap_or_default()
        } else {
            visible
        };
        if text.trim().is_empty() && out.images.is_empty() && out.files.is_empty() {
            text = describe(kind, body, &["file_name", "name", "title"]);
        }
        out.text = text;
        return out;
    }
    let (images, files) = parse_feishu_message_attachments(kind, body);
    let mut text = match kind {
        "red_packet" | "hongbao" => match field(body, "text") {
            Some(text) if text.contains("红包") => text.to_owned(),
            Some(text) => format!("[红包] {text}"),
            None => "[红包]".to_owned(),
        },
        "text" => body["text"]
            .as_str()
            .or_else(|| body.as_str())
            .unwrap_or_default()
            .to_owned(),
        "post" => extract_feishu_message_text(body, mentions),
        "merge_forward" => describe("合并转发", body, &["title"]),
        "image" | "file" => String::new(),
        "media" | "video" | "audio" => {
            let label = if kind == "audio" {
                "语音消息"
            } else {
                "视频消息"
            };
            let mut summary = describe(label, body, &["file_name", "text"]);
            if let Some(ms) = json_u64_from_string_or_number(&body["duration"]) {
                summary.push_str(&format!(" ({})", format_feishu_duration_ms(ms)));
            }
            summary
        }
        "folder" => describe("文件夹消息", body, &["file_name", "name"]),
        "sticker" => describe("表情包消息", body, &["emoji_type", "name", "file_key"]),
        "share_chat" | "share_user" => {
            let (label, key) = if kind == "share_chat" {
                ("群名片", "chat_id")
            } else {
                ("个人名片", "user_id")
            };
            let mut summary = describe(label, body, &["chat_name", "user_name", "name"]);
            if let Some(id) = field(body, key).or_else(|| field(body, "open_id")) {
                summary.push_str(&format!(" {key}={id}"));
            }
            summary
        }
        "location" => {
            let mut summary = describe("位置消息", body, &["name", "address"]);
            let lat = scalar(&body["latitude"]);
            let lon = scalar(&body["longitude"]);
            if !lat.is_empty() && !lon.is_empty() {
                summary.push_str(&format!(" ({lat}, {lon})"));
            }
            summary
        }
        "system" => system_message(body),
        "vote" => {
            let mut summary = describe("投票消息", body, &["topic", "title"]);
            if let Some(options) = body["options"].as_array() {
                let choices = options
                    .iter()
                    .map(scalar)
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>();
                if !choices.is_empty() {
                    summary.push_str(&format!(" | 选项: {}", choices.join(" / ")));
                }
            }
            summary
        }
        "video_chat" | "calendar" | "general_calendar" | "share_calendar_event" => {
            let label = match kind {
                "calendar" => "日程邀请",
                "share_calendar_event" => "日程分享",
                "general_calendar" => "日程卡片",
                _ => "视频通话",
            };
            let mut summary = describe(label, body, &["topic", "summary", "location"]);
            for (key, when) in [("start_time", "开始"), ("end_time", "结束")] {
                if let Some(ms) = json_u64_from_string_or_number(&body[key]) {
                    summary.push_str(&format!(" {when}: {}", format_feishu_timestamp_ms(ms)));
                }
            }
            summary
        }
        "todo" => {
            let mut summary = format!(
                "[飞书任务] {}",
                extract_feishu_message_text(&body["summary"], mentions)
            );
            summary.truncate(summary.trim_end().len());
            if let Some(id) = field(body, "task_id") {
                summary.push_str(&format!(" task_id={id}"));
            }
            if let Some(ms) = json_u64_from_string_or_number(&body["due_time"]) {
                summary.push_str(&format!(" 截止 {}", format_feishu_timestamp_ms(ms)));
            }
            summary
        }
        _ => describe(
            kind,
            body,
            &["title", "text", "summary", "content", "name", "description"],
        ),
    };
    if text.trim().is_empty() && images.is_empty() && files.is_empty() {
        text = describe(kind, body, &["file_name", "name", "title"]);
    }
    Parsed {
        text,
        images,
        files,
    }
}

#[cfg(test)]
mod tests;
