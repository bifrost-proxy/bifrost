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

static MD_AT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<at\s+(?:user_id|id)=["']?([^"' >]+)["']?\s*>[^<]*</at>"#).unwrap()
});
static MD_IMG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\((img_[a-zA-Z0-9_-]+)\)").unwrap());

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
                "md" => MD_AT
                    .replace_all(text, |m: &regex::Captures<'_>| {
                        mentions
                            .iter()
                            .find(|item| item.open_id.as_deref() == Some(&m[1]) || item.key == m[1])
                            .map(|item| item.key.clone())
                            .unwrap_or_else(|| m[0].to_owned())
                    })
                    .into_owned(),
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

impl Parsed {
    fn collect(&mut self, kind: &str, body: &Value) {
        match kind {
            "image" | "media" | "video" | "audio" | "file" => self.resources(kind, body),
            "post" => self.resources(kind, locale(body)),
            "todo" => self.resources("post", locale(&body["summary"])),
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
        "interactive" | "card" => {
            let visible = message_read::extract_card_text(body);
            if visible.is_empty() {
                field(body, "card_id")
                    .map(|id| format!("[飞书卡片] card_id={id}"))
                    .unwrap_or_default()
            } else {
                visible
            }
        }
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
