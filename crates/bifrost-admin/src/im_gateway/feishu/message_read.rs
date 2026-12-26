use super::message_content::field;
use super::*;
use serde_json::{json, Value};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FeishuFetchedMessage {
    pub message_id: String,
    pub chat_id: String,
    pub sender_id: String,
    pub sender_type: Option<String>,
    pub msg_type: String,
    pub text: String,
    pub mentions: Vec<ImMention>,
    pub images: Vec<ImImageAttachment>,
    pub files: Vec<ImFileAttachment>,
    pub raw_content: serde_json::Value,
    pub create_time: Option<u64>,
    pub update_time: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct FeishuFetchedThreadMessages {
    pub messages: Vec<FeishuFetchedMessage>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default)]
pub struct FeishuContainerMessagesQuery<'a> {
    pub container_id_type: &'a str,
    pub container_id: &'a str,
    pub start_time: Option<&'a str>,
    pub end_time: Option<&'a str>,
    pub sort_type: Option<&'a str>,
    pub limit: Option<usize>,
    pub page_token: Option<&'a str>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FeishuContainerMessagesPage {
    pub container_id_type: String,
    pub container_id: String,
    pub messages: Vec<FeishuFetchedMessage>,
    pub has_more: bool,
    pub page_token: Option<String>,
    pub truncated: bool,
}

const MESSAGE_CACHE_TTL_SECS: u64 = 60;
const MESSAGE_CACHE_MAX_ENTRIES: usize = 512;
pub const DEFAULT_THREAD_FETCH_MAX_MESSAGES: usize = 100;
pub const DEFAULT_CONTAINER_FETCH_LIMIT: usize = 20;
pub const MAX_CONTAINER_FETCH_LIMIT: usize = 100;
const CONTAINER_FETCH_PAGE_SIZE: usize = 50;
const MAX_CONTAINER_FETCH_PAGES: usize = 4;
const MAX_THREAD_ITEM_HYDRATIONS: usize = 5;

impl FeishuProvider {
    /// Fetch one referenced message with a short-lived in-memory cache (60s TTL).
    /// Useful for high-frequency lookups such as reaction event hydration.
    pub async fn fetch_message_cached(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
    ) -> Result<FeishuFetchedMessage> {
        let trimmed = message_id.trim();
        let cache_key = (
            format!(
                "{}|{}",
                Self::base_url(config),
                config.app_id.as_deref().unwrap_or_default()
            ),
            trimmed.to_string(),
        );
        let now = current_timestamp_secs();
        {
            let cache = self.message_cache.read();
            if let Some((msg, expires_at)) = cache.get(&cache_key) {
                if now < *expires_at {
                    return Ok(msg.clone());
                }
            }
        }
        let fetched = self.fetch_message(config, trimmed).await?;
        {
            let mut cache = self.message_cache.write();
            if cache.len() >= MESSAGE_CACHE_MAX_ENTRIES {
                cache.retain(|_, (_, exp)| *exp > now);
                if cache.len() >= MESSAGE_CACHE_MAX_ENTRIES {
                    if let Some(first_key) = cache.keys().next().cloned() {
                        cache.remove(&first_key);
                    }
                }
            }
            cache.insert(
                cache_key,
                (fetched.clone(), now.saturating_add(MESSAGE_CACHE_TTL_SECS)),
            );
        }
        Ok(fetched)
    }

    /// Fetch one referenced message from Feishu. This is intentionally the
    /// source of truth for group replies: multiple Bifrost providers may run on
    /// different machines and therefore cannot depend on shared process memory
    /// or a shared local database to understand another bot's output.
    pub async fn fetch_message(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
    ) -> Result<FeishuFetchedMessage> {
        self.fetch_message_with_options(config, message_id, true)
            .await
    }

    pub async fn fetch_message_with_options(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
        expand_forward: bool,
    ) -> Result<FeishuFetchedMessage> {
        let message_id = message_id.trim();
        let mut items = self
            .fetch_message_with_card_format(config, message_id, true)
            .await?;
        // CardKit IDs need the default presentation. Retry the whole envelope
        // at most once, including when the ID is inside a forwarded conversation.
        let missing: Vec<_> = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                (is_card(item)
                    && item["deleted"] != true
                    && extract_card_text(&decode_content(&item["body"]["content"])).is_empty())
                .then_some(index)
            })
            .collect();
        if !missing.is_empty() {
            match self
                .fetch_message_with_card_format(config, message_id, false)
                .await
            {
                Ok(visible) => {
                    for index in missing {
                        let item = &mut items[index];
                        if let Some(other) = visible.iter().find(|v| {
                            is_card(v)
                                && v["message_id"] == item["message_id"]
                                && v["chat_id"] == item["chat_id"]
                                && v["upper_message_id"] == item["upper_message_id"]
                        }) {
                            item["body"] = other["body"].clone();
                            item["deleted"] = other["deleted"].clone();
                        }
                    }
                }
                Err(error) => warn!(%message_id,%error,"Feishu card presentation unavailable"),
            }
        }
        parse_items_with_options(message_id, &items, expand_forward)
    }

    async fn fetch_message_with_card_format(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
        original_card_json: bool,
    ) -> Result<Vec<Value>> {
        let message_id = message_id.trim();
        if message_id.is_empty() {
            return Err(bifrost_core::BifrostError::Config(
                "Feishu referenced message_id is empty".to_string(),
            ));
        }
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let mut request = self
            .http
            .get(format!("{base_url}/im/v1/messages/{message_id}"))
            .header("Authorization", format!("Bearer {token}"))
            .query(&[("user_id_type", "open_id")]);
        if original_card_json {
            request = request.query(&[("card_msg_content_type", "user_card_content")]);
        }
        let response = request.send().await.map_err(|error| {
            bifrost_core::BifrostError::Network(format!(
                "fetch Feishu referenced message request failed: {error}"
            ))
        })?;
        let mut value: serde_json::Value = response.json().await.map_err(|error| {
            bifrost_core::BifrostError::Network(format!(
                "fetch Feishu referenced message response parse failed: {error}"
            ))
        })?;
        let code = value
            .get("code")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or_default();
        if code != 0 {
            let message = value
                .get("msg")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            if is_message_read_permission_error(code, message) {
                return Err(bifrost_core::BifrostError::Config(
                    message_read_permission_help(config.app_id.as_deref()),
                ));
            }
            return Err(bifrost_core::BifrostError::Network(format!(
                "fetch Feishu referenced message failed: code={code}, msg={message}"
            )));
        }
        Ok(value
            .pointer_mut("/data/items")
            .and_then(Value::as_array_mut)
            .map(std::mem::take)
            .unwrap_or_default())
    }

    /// Fetch bounded messages inside a Feishu chat or thread
    /// (`GET /open-apis/im/v1/messages?container_id_type=chat|thread&container_id=<id>`).
    pub async fn fetch_container_messages(
        &self,
        config: &ImProviderConfig,
        query: &FeishuContainerMessagesQuery<'_>,
    ) -> Result<FeishuContainerMessagesPage> {
        let container_id_type = query.container_id_type.trim();
        if !matches!(container_id_type, "chat" | "thread") {
            return Err(bifrost_core::BifrostError::Config(format!(
                "Feishu container_id_type must be 'chat' or 'thread', got '{container_id_type}'"
            )));
        }
        let container_id = query.container_id.trim();
        if container_id.is_empty() {
            return Err(bifrost_core::BifrostError::Config(format!(
                "Feishu {container_id_type}_id is empty"
            )));
        }
        let requested_limit = query.limit.unwrap_or(DEFAULT_CONTAINER_FETCH_LIMIT);
        if requested_limit == 0 || requested_limit > MAX_CONTAINER_FETCH_LIMIT {
            return Err(bifrost_core::BifrostError::Config(format!(
                "limit must be between 1 and {MAX_CONTAINER_FETCH_LIMIT}, got {requested_limit}"
            )));
        }
        let sort_type = match query.sort_type.map(str::trim).filter(|s| !s.is_empty()) {
            None => "ByCreateTimeAsc",
            Some("ByCreateTimeAsc" | "asc") => "ByCreateTimeAsc",
            Some("ByCreateTimeDesc" | "desc") => "ByCreateTimeDesc",
            Some(other) => {
                return Err(bifrost_core::BifrostError::Config(format!(
                    "sort_type must be ByCreateTimeAsc/asc or ByCreateTimeDesc/desc, got '{other}'"
                )));
            }
        };

        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;

        let mut messages = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();
        let mut page_token = query
            .page_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let mut has_more = false;
        let mut truncated = false;
        let mut hydrated_count = 0usize;

        for page in 0..MAX_CONTAINER_FETCH_PAGES {
            let remaining = requested_limit.saturating_sub(messages.len());
            if remaining == 0 {
                break;
            }
            let page_size = remaining.min(CONTAINER_FETCH_PAGE_SIZE).to_string();
            let mut request = self
                .http
                .get(format!("{base_url}/im/v1/messages"))
                .header("Authorization", format!("Bearer {token}"))
                .query(&[
                    ("container_id_type", container_id_type),
                    ("container_id", container_id),
                    ("sort_type", sort_type),
                    ("page_size", page_size.as_str()),
                ]);
            if let Some(start) = query.start_time.map(str::trim).filter(|s| !s.is_empty()) {
                request = request.query(&[("start_time", start)]);
            }
            if let Some(end) = query.end_time.map(str::trim).filter(|s| !s.is_empty()) {
                request = request.query(&[("end_time", end)]);
            }
            if let Some(ref pt) = page_token {
                request = request.query(&[("page_token", pt.as_str())]);
            }
            let response = request.send().await.map_err(|error| {
                bifrost_core::BifrostError::Network(format!(
                    "fetch Feishu {container_id_type} messages request failed: {error}"
                ))
            })?;
            let value: Value = response.json().await.map_err(|error| {
                bifrost_core::BifrostError::Network(format!(
                    "fetch Feishu {container_id_type} messages response parse failed: {error}"
                ))
            })?;
            let code = value
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            if code != 0 {
                let message = value.get("msg").and_then(Value::as_str).unwrap_or_default();
                if is_message_read_permission_error(code, message) {
                    return Err(bifrost_core::BifrostError::Config(
                        message_read_permission_help(config.app_id.as_deref()),
                    ));
                }
                return Err(bifrost_core::BifrostError::Network(format!(
                    "fetch Feishu {container_id_type} messages failed: code={code}, msg={message}"
                )));
            }
            let items = value
                .pointer("/data/items")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    bifrost_core::BifrostError::Network(format!(
                        "fetch Feishu {container_id_type} messages response missing data.items"
                    ))
                })?;

            for item in items {
                if messages.len() >= requested_limit {
                    truncated = true;
                    break;
                }
                let Some(message_id) = field(item, "message_id") else {
                    continue;
                };
                if !seen_ids.insert(message_id.to_string()) {
                    continue;
                }
                let mut parsed = parse_single_item(message_id, item, &[], true);
                let needs_hydration = item["deleted"] != true
                    && hydrated_count < MAX_THREAD_ITEM_HYDRATIONS
                    && (parsed.msg_type == "merge_forward"
                        || (is_card(item) && extract_card_text(&parsed.raw_content).is_empty()));
                if needs_hydration {
                    hydrated_count += 1;
                    match self.fetch_message(config, message_id).await {
                        Ok(expanded)
                            if expanded.chat_id.is_empty()
                                || parsed.chat_id.is_empty()
                                || expanded.chat_id == parsed.chat_id =>
                        {
                            parsed = expanded;
                        }
                        Ok(_) => {
                            warn!(%message_id, "Feishu container item hydration chat_id mismatch");
                        }
                        Err(error) => {
                            warn!(%message_id, %error, "Feishu container item hydration failed");
                        }
                    }
                }
                messages.push(parsed);
            }

            has_more = value
                .pointer("/data/has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            page_token = value
                .pointer("/data/page_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            if !has_more || page_token.is_none() {
                break;
            }
            if messages.len() >= requested_limit || page + 1 >= MAX_CONTAINER_FETCH_PAGES {
                truncated = true;
                break;
            }
        }

        if sort_type == "ByCreateTimeDesc" {
            messages.sort_by_key(|m| std::cmp::Reverse(m.create_time.unwrap_or(0)));
        } else {
            messages.sort_by_key(|m| m.create_time.unwrap_or(u64::MAX));
        }

        Ok(FeishuContainerMessagesPage {
            container_id_type: container_id_type.to_string(),
            container_id: container_id.to_string(),
            messages,
            has_more,
            page_token,
            truncated,
        })
    }

    /// Fetch bounded chronological messages inside a Feishu thread
    /// (`GET /open-apis/im/v1/messages?container_id_type=thread&container_id=<thread_id>`).
    pub async fn fetch_thread_messages(
        &self,
        config: &ImProviderConfig,
        thread_id: &str,
        max_messages: usize,
    ) -> Result<FeishuFetchedThreadMessages> {
        let limit = max_messages.clamp(1, MAX_CONTAINER_FETCH_LIMIT);
        let page = self
            .fetch_container_messages(
                config,
                &FeishuContainerMessagesQuery {
                    container_id_type: "thread",
                    container_id: thread_id,
                    start_time: None,
                    end_time: None,
                    sort_type: Some("ByCreateTimeAsc"),
                    limit: Some(limit),
                    page_token: None,
                },
            )
            .await?;
        Ok(FeishuFetchedThreadMessages {
            messages: page.messages,
            truncated: page.truncated,
        })
    }
}

fn is_card(item: &Value) -> bool {
    matches!(field(item, "msg_type"), Some("interactive" | "card"))
}

#[cfg(test)]
pub(super) fn parse_items(message_id: &str, items: &[Value]) -> Result<FeishuFetchedMessage> {
    parse_items_with_options(message_id, items, true)
}

pub(super) fn parse_items_with_options(
    message_id: &str,
    items: &[Value],
    expand_forward: bool,
) -> Result<FeishuFetchedMessage> {
    let item = items
        .iter()
        .find(|v| field(v, "message_id") == Some(message_id))
        .ok_or_else(|| {
            bifrost_core::BifrostError::NotFound(format!(
                "Feishu referenced message not found: {message_id}"
            ))
        })?;
    Ok(parse_single_item(message_id, item, items, expand_forward))
}

fn parse_single_item(
    message_id: &str,
    item: &Value,
    items: &[Value],
    expand_forward: bool,
) -> FeishuFetchedMessage {
    let mut raw_content = decode_content(&item["body"]["content"]);
    let msg_type = field(item, "msg_type").unwrap_or("unknown").to_owned();
    let mentions = parse_feishu_mentions(item.get("mentions"));
    let message_content::Parsed {
        text,
        images,
        files,
    } = if item["deleted"] == true {
        raw_content = Value::Null;
        message_content::Parsed {
            text: "[已撤回/删除的消息]".into(),
            ..Default::default()
        }
    } else if msg_type == "merge_forward" && expand_forward {
        let (mut text, children) = forwarded_messages(message_id, field(item, "chat_id"), items);
        // Some clients forward an excerpt on the envelope with blank text children.
        if items.iter().all(|item| item["deleted"] != true)
            && children.iter().all(|child| {
                child["msg_type"] == "text"
                    && field(&child["content"], "text").is_none()
                    && child["content"]
                        .as_str()
                        .is_none_or(|s| s.trim().is_empty())
            })
        {
            if let Some(excerpt) = field(&raw_content, "text") {
                text = bifrost_core::text::truncate_chars_with_ellipsis(excerpt, 16_000);
            }
        }
        raw_content = json!({"_bifrost_merge_forward_items":children});
        let (images, files) = parse_feishu_message_attachments(&msg_type, &raw_content);
        message_content::Parsed {
            text,
            images,
            files,
        }
    } else if msg_type == "merge_forward" {
        message_content::Parsed {
            text: "[合并转发消息（未展开）]".into(),
            ..Default::default()
        }
    } else {
        parse_message(&msg_type, &raw_content, &mentions)
    };
    FeishuFetchedMessage {
        message_id: item
            .get("message_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or(message_id)
            .to_string(),
        chat_id: item
            .get("chat_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        sender_id: item
            .get("sender")
            .and_then(|sender| sender.get("id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
        sender_type: item
            .get("sender")
            .and_then(|sender| sender.get("sender_type"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        msg_type,
        text,
        mentions,
        images,
        files,
        raw_content,
        create_time: item
            .get("create_time")
            .and_then(json_u64_from_string_or_number),
        update_time: item
            .get("update_time")
            .and_then(json_u64_from_string_or_number),
    }
}

pub(super) fn is_message_read_permission_error(code: i64, message: &str) -> bool {
    matches!(code, 230027 | 99991672 | 99991679)
        || message.to_ascii_lowercase().contains("permission")
        || message.contains("权限")
        || message.contains("scope")
}

pub(super) fn message_read_permission_help(app_id: Option<&str>) -> String {
    let app = app_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| format!("（App ID: `{value}`）"))
        .unwrap_or_default();
    format!(
        "当前飞书机器人{app}没有读取被引用群消息的权限。请在飞书开放平台进入该应用的「权限管理」，申请 `im:message:readonly`（获取单聊、群组消息）和 `im:message.group_msg`（获取群组中所有消息），然后创建并发布新版本使权限生效。权限生效后重新引用这条消息并 @ 机器人。"
    )
}

pub(super) fn extract_card_text(card: &serde_json::Value) -> String {
    const MAX_CARD_TEXT_CHARS: usize = 16_000;

    fn collect(value: &serde_json::Value, field: Option<&str>, parts: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                let tag = map
                    .get("tag")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if matches!(
                    tag,
                    "button"
                        | "action"
                        | "select_static"
                        | "multi_select_static"
                        | "overflow"
                        | "date_picker"
                        | "picker_time"
                        | "picker_datetime"
                ) {
                    return;
                }
                if tag == "a" && (value["text"].is_string() || value["href"].is_string()) {
                    let link = message_content::extract_feishu_message_text(value, &[]);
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
                                    let name = message_content::field(col, "name")?;
                                    let text = message_content::scalar(&row[name]);
                                    let label =
                                        message_content::field(col, "display_name").unwrap_or(name);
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
                if matches!(tag, "img" | "image") {
                    parts.push("[卡片图片]".to_owned());
                }
                if tag == "at" {
                    if let Some(user) = message_content::field(value, "user_name")
                        .or_else(|| message_content::field(value, "user_id"))
                    {
                        parts.push(user.to_owned());
                    }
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
                ] {
                    if let Some(child) = map.get(key) {
                        if key.starts_with("i18n_") {
                            collect(message_content::locale(child), Some("content"), parts);
                        } else {
                            collect(child, Some(key), parts);
                        }
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect(item, field, parts);
                }
            }
            serde_json::Value::String(text)
                if matches!(
                    field,
                    Some("content" | "text" | "title" | "summary" | "subtitle" | "alt")
                ) =>
            {
                let text = text.trim();
                if !text.is_empty() && parts.last().is_none_or(|last| last != text) {
                    parts.push(text.to_string());
                }
            }
            _ => {}
        }
    }

    let mut parts = Vec::new();
    collect(card, None, &mut parts);
    bifrost_core::text::truncate_chars(&parts.join("\n"), MAX_CARD_TEXT_CHARS)
}

// GET returns a flat list. Only follow upper_message_id edges reachable
// from the requested container. Never issue a GET for a child identifier.
fn forwarded_messages(root: &str, chat: Option<&str>, items: &[Value]) -> (String, Vec<Value>) {
    use std::collections::HashSet;
    let mut by_parent: HashMap<&str, Vec<&Value>> = HashMap::new();
    for item in items {
        // Forwarding can cross chats. Explicit edges identify the forwarded
        // children. Do not attach unrelated top-level items from other chats.
        if field(item, "upper_message_id").is_none()
            && field(item, "chat_id").is_some_and(|id| Some(id) != chat)
        {
            continue;
        }
        if field(item, "message_id") != Some(root) {
            by_parent
                .entry(field(item, "upper_message_id").unwrap_or(root))
                .or_default()
                .push(item);
        }
    }
    for siblings in by_parent.values_mut() {
        siblings.sort_by_key(|item| {
            json_u64_from_string_or_number(&item["create_time"]).unwrap_or(u64::MAX)
        });
    }
    let mut leaf_count = 0;
    let mut stack = Vec::new();
    let mut seen = HashSet::from([root]);
    let mut children = Vec::new();
    let mut lines = vec!["[合并转发]".to_owned()];
    let mut length = 0;
    let mut push_children = |id: &str, depth: usize, stack: &mut Vec<_>| {
        if let Some(group) = by_parent.remove(id) {
            stack.extend(group.into_iter().rev().map(|v| (v, depth)));
        }
    };
    push_children(root, 0, &mut stack);
    while let Some((item, depth)) = stack.pop() {
        if lines.len() > 200 || length >= 16000 {
            lines.push("[其余转发内容已截断]".into());
            break;
        }
        let id = field(item, "message_id");
        if id.is_some_and(|id| !seen.insert(id)) {
            continue;
        }
        let kind = field(item, "msg_type").unwrap_or("unknown");
        let sender = field(&item["sender"], "name")
            .or_else(|| field(&item["sender"], "id"))
            .unwrap_or("未知发送者");
        let role = if item["sender"]["sender_type"] == "app" {
            " (bot)"
        } else {
            ""
        };
        let prefix = format!("{}- {sender}{role}：", "  ".repeat(depth));
        if item["deleted"] == true {
            let line = format!("{prefix}[已撤回/删除的消息]");
            length += line.chars().count();
            lines.push(line);
            continue;
        }
        let body = decode_content(&item["body"]["content"]);
        let text = if kind == "merge_forward" {
            if let Some(id) = id.filter(|_| depth < 8) {
                let before = stack.len();
                push_children(id, depth + 1, &mut stack);
                if stack.len() == before {
                    "[嵌套合并转发（无子消息）]".to_owned()
                } else {
                    "[嵌套合并转发]".to_owned()
                }
            } else {
                "[嵌套转发未展开]".to_owned()
            }
        } else {
            leaf_count += 1;
            let mentions = parse_feishu_mentions(item.get("mentions"));
            let parsed = parse_message(kind, &body, &mentions);
            let mut text =
                super::super::group_context::render_message_mentions(&parsed.text, &mentions);
            if !parsed.images.is_empty() {
                text.push_str("[图片]");
            }
            for file in parsed.files {
                text.push_str(&format!(
                    "[文件 {}]",
                    file.name.as_deref().unwrap_or(&file.file_key)
                ));
            }
            text
        };
        let line = bifrost_core::text::truncate_chars_with_ellipsis(
            &format!("{prefix}{text}"),
            16000 - length,
        );
        length += line.chars().count();
        lines.push(line);
        children.push(json!({"message_id":id,"msg_type":kind,"content":body}));
    }
    if lines.len() == 1 {
        return ("[合并转发消息（暂无可读取的子消息）]".into(), children);
    }
    lines[0] = format!("[合并转发消息（共 {leaf_count} 条子消息）]");
    (lines.join("\n"), children)
}

#[cfg(test)]
mod tests;
