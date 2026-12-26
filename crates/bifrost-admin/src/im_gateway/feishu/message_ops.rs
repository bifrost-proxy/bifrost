use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use bifrost_core::{BifrostError, Result};

use super::{
    build_post_markdown_content, current_timestamp_ms, extract_comment_user_open_id, hex_encode,
    json_non_empty_string, json_u64_from_string_or_number, FeishuProvider,
};
use crate::im_gateway::types::{
    ImEvent, ImEventMessage, ImEventSource, ImProviderConfig, ImProviderType, SendResult,
};
use ring::digest::{digest, SHA256};

pub const MESSAGE_RECALLED_EVENT_TYPE: &str = "message.recalled";
pub const MESSAGE_REACTION_DELETED_EVENT_TYPE: &str = "message.reaction.deleted";
pub const CHAT_UPDATED_EVENT_TYPE: &str = "conversation.updated";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeishuRecallErrorKind {
    AlreadyRecalled,
    TimeoutExpired,
    PermissionDenied,
    ApiError,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeishuRecallFailure {
    pub kind: FeishuRecallErrorKind,
    pub code: Option<i64>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuReactionItem {
    pub reaction_id: String,
    pub emoji_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_time: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuReactionListPage {
    pub items: Vec<FeishuReactionItem>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuEditResult {
    pub message_id: String,
    pub kind: String,
    pub updated: bool,
}

pub fn classify_feishu_recall_error(code: i64, msg: &str) -> FeishuRecallFailure {
    let lower = msg.to_ascii_lowercase();
    if code == 230011
        || lower.contains("withdrawn")
        || lower.contains("recalled")
        || msg.contains("撤回")
    {
        if lower.contains("time")
            || lower.contains("expire")
            || lower.contains("exceed")
            || msg.contains("超时")
            || msg.contains("超过")
        {
            return FeishuRecallFailure {
                kind: FeishuRecallErrorKind::TimeoutExpired,
                code: Some(code),
                message: format!("消息已超过飞书撤回时间限制，无法撤回 (code={code}, msg={msg})"),
            };
        }
        return FeishuRecallFailure {
            kind: FeishuRecallErrorKind::AlreadyRecalled,
            code: Some(code),
            message: format!("消息已撤回或不存在 (code={code}, msg={msg})"),
        };
    }
    if code == 230025
        || lower.contains("timeout")
        || lower.contains("time limit")
        || msg.contains("超时")
        || msg.contains("超过撤回时间")
    {
        return FeishuRecallFailure {
            kind: FeishuRecallErrorKind::TimeoutExpired,
            code: Some(code),
            message: format!("消息已超过飞书撤回时间限制，无法撤回 (code={code}, msg={msg})"),
        };
    }
    if matches!(code, 230027 | 99991672 | 99991679)
        || lower.contains("permission")
        || msg.contains("权限")
    {
        return FeishuRecallFailure {
            kind: FeishuRecallErrorKind::PermissionDenied,
            code: Some(code),
            message: format!(
                "缺少撤回消息所需飞书权限（im:message 或 im:message:recall）或无权撤回该消息 (code={code}, msg={msg})"
            ),
        };
    }
    FeishuRecallFailure {
        kind: FeishuRecallErrorKind::ApiError,
        code: Some(code),
        message: format!("飞书撤回消息失败 (code={code}, msg={msg})"),
    }
}

pub fn format_feishu_edit_error(operation: &str, code: i64, msg: &str) -> BifrostError {
    let lower = msg.to_ascii_lowercase();
    if code == 230011 {
        return BifrostError::Config(format!(
            "{operation}失败：消息已撤回或不存在 (code={code}, msg={msg})"
        ));
    }
    if matches!(code, 230070 | 230071)
        || lower.contains("edit limit")
        || lower.contains("20 times")
        || msg.contains("20")
        || msg.contains("次数上限")
    {
        return BifrostError::Config(format!(
            "{operation}失败：已达到飞书单条消息最多编辑 20 次的上限 (code={code}, msg={msg})"
        ));
    }
    if matches!(code, 230073 | 230002)
        || lower.contains("not sender")
        || lower.contains("only sender")
        || msg.contains("本人")
        || msg.contains("发送者")
    {
        return BifrostError::Config(format!(
            "{operation}失败：飞书仅允许编辑机器人自身发出的消息 (code={code}, msg={msg})"
        ));
    }
    if matches!(code, 230027 | 99991672 | 99991679)
        || lower.contains("permission")
        || msg.contains("权限")
    {
        return BifrostError::Config(format!(
            "{operation}失败：缺少飞书消息编辑权限（im:message / im:message:send_as_bot / im:message:update）(code={code}, msg={msg})"
        ));
    }
    BifrostError::Network(format!("{operation} failed: code={code}, msg={msg}"))
}

/// Translate `FeishuProvider::patch_card` error strings containing `code=..., msg=...`
/// into the same actionable edit errors used by `edit_text_or_post_message`.
pub fn translate_feishu_patch_card_error(error: BifrostError) -> BifrostError {
    let raw = error.to_string();
    if let Some((_, tail)) = raw.split_once("code=") {
        let (code_str, msg) = tail.split_once(", msg=").unwrap_or((tail, ""));
        if let Ok(code) = code_str.trim().parse::<i64>() {
            return format_feishu_edit_error("patch_card", code, msg.trim());
        }
    }
    error
}

impl FeishuProvider {
    /// Recall a message via `DELETE /open-apis/im/v1/messages/:message_id` and
    /// return classified Feishu error details on non-zero error codes.
    pub async fn recall_message_detailed(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
    ) -> std::result::Result<(), FeishuRecallFailure> {
        let message_id = message_id.trim();
        if message_id.is_empty() {
            return Err(FeishuRecallFailure {
                kind: FeishuRecallErrorKind::ApiError,
                code: None,
                message: "message_id must not be empty".to_string(),
            });
        }
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self
            .get_tenant_token(config, app_secret)
            .await
            .map_err(|error| FeishuRecallFailure {
                kind: FeishuRecallErrorKind::ApiError,
                code: None,
                message: error.to_string(),
            })?;
        let url = format!(
            "{base_url}/im/v1/messages/{}",
            urlencoding::encode(message_id)
        );
        let resp = self
            .http
            .delete(&url)
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .map_err(|error| FeishuRecallFailure {
                kind: FeishuRecallErrorKind::ApiError,
                code: None,
                message: format!("feishu recall message request failed: {error}"),
            })?;
        let body: Value = resp.json().await.map_err(|error| FeishuRecallFailure {
            kind: FeishuRecallErrorKind::ApiError,
            code: None,
            message: format!("feishu recall message response parse failed: {error}"),
        })?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or_default();
        if code != 0 {
            let msg = body.get("msg").and_then(Value::as_str).unwrap_or_default();
            return Err(classify_feishu_recall_error(code, msg));
        }
        Ok(())
    }

    /// Edit a previously sent `text` or `post` message in place via
    /// `PUT /open-apis/im/v1/messages/:message_id`.
    pub async fn edit_text_or_post_message(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
        kind: &str,
        text: &str,
    ) -> Result<FeishuEditResult> {
        let message_id = message_id.trim();
        if message_id.is_empty() {
            return Err(BifrostError::Config("message_id is required".to_string()));
        }
        let (msg_type, content_value) = match kind {
            "text" => ("text", json!({ "text": text })),
            "post" => ("post", build_post_markdown_content(text)),
            other => {
                return Err(BifrostError::Config(format!(
                    "edit_text_or_post_message supports 'text' or 'post', got '{other}'"
                )));
            }
        };
        let content_str = serde_json::to_string(&content_value).map_err(|error| {
            BifrostError::Parse(format!("failed to serialize edit content: {error}"))
        })?;

        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let url = format!(
            "{base_url}/im/v1/messages/{}",
            urlencoding::encode(message_id)
        );
        let resp = self
            .http
            .put(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "msg_type": msg_type,
                "content": content_str,
            }))
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!("feishu edit message request failed: {error}"))
            })?;
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!(
                "feishu edit message response parse failed: {error}"
            ))
        })?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or_default();
        if code != 0 {
            let msg = body.get("msg").and_then(Value::as_str).unwrap_or_default();
            return Err(format_feishu_edit_error("edit_message", code, msg));
        }
        Ok(FeishuEditResult {
            message_id: message_id.to_string(),
            kind: msg_type.to_string(),
            updated: true,
        })
    }

    /// List reactions on a message via
    /// `GET /open-apis/im/v1/messages/:message_id/reactions`.
    pub async fn list_reactions(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
        reaction_type: Option<&str>,
        page_size: Option<usize>,
        page_token: Option<&str>,
    ) -> Result<FeishuReactionListPage> {
        let message_id = message_id.trim();
        if message_id.is_empty() {
            return Err(BifrostError::Config("message_id is required".to_string()));
        }
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let url = format!(
            "{base_url}/im/v1/messages/{}/reactions",
            urlencoding::encode(message_id)
        );
        let mut request = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .query(&[("user_id_type", "open_id")]);
        if let Some(emoji) = reaction_type.map(str::trim).filter(|s| !s.is_empty()) {
            request = request.query(&[("reaction_type", emoji)]);
        }
        if let Some(size) = page_size {
            let clamped = size.clamp(1, 50).to_string();
            request = request.query(&[("page_size", clamped.as_str())]);
        }
        if let Some(pt) = page_token.map(str::trim).filter(|s| !s.is_empty()) {
            request = request.query(&[("page_token", pt)]);
        }
        let resp = request.send().await.map_err(|error| {
            BifrostError::Network(format!("feishu list_reactions request failed: {error}"))
        })?;
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!(
                "feishu list_reactions response parse failed: {error}"
            ))
        })?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or_default();
        if code != 0 {
            let msg = body.get("msg").and_then(Value::as_str).unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "feishu list_reactions failed: code={code}, msg={msg}"
            )));
        }
        let items = body
            .pointer("/data/items")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(parse_reaction_item).collect())
            .unwrap_or_default();
        let has_more = body
            .pointer("/data/has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let page_token = body
            .pointer("/data/page_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
        Ok(FeishuReactionListPage {
            items,
            has_more,
            page_token,
        })
    }

    /// Find the latest reaction_id added by this bot matching `emoji_type`.
    pub async fn find_latest_self_reaction_id(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
        emoji_type: &str,
    ) -> Result<Option<String>> {
        let emoji_type = emoji_type.trim();
        let app_id = config
            .app_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut page_token: Option<String> = None;
        let mut best: Option<(u64, String)> = None;

        for _ in 0..10 {
            let page = self
                .list_reactions(
                    config,
                    message_id,
                    Some(emoji_type),
                    Some(50),
                    page_token.as_deref(),
                )
                .await?;
            for item in page.items {
                if !item.emoji_type.eq_ignore_ascii_case(emoji_type) {
                    continue;
                }
                if !is_self_bot_reaction(&item, app_id) {
                    continue;
                }
                let action_time = item
                    .action_time
                    .as_deref()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                if best
                    .as_ref()
                    .is_none_or(|(best_time, _)| action_time >= *best_time)
                {
                    best = Some((action_time, item.reaction_id));
                }
            }
            if !page.has_more || page.page_token.is_none() {
                break;
            }
            page_token = page.page_token;
        }
        Ok(best.map(|(_, rid)| rid))
    }

    /// Forward a single message via
    /// `POST /open-apis/im/v1/messages/:message_id/forward?receive_id_type=...`.
    pub async fn forward_message(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
        receive_id_type: &str,
        receive_id: &str,
    ) -> Result<SendResult> {
        let message_id = message_id.trim();
        if message_id.is_empty() {
            return Err(BifrostError::Config("message_id is required".to_string()));
        }
        let base_url = Self::base_url(config);
        let url = format!(
            "{base_url}/im/v1/messages/{}/forward?receive_id_type={}",
            urlencoding::encode(message_id),
            urlencoding::encode(receive_id_type.trim())
        );
        self.post_forward_request(
            config,
            &url,
            &json!({ "receive_id": receive_id.trim() }),
            "forward_message",
        )
        .await
    }

    /// Merge-forward multiple messages via
    /// `POST /open-apis/im/v1/messages/merge_forward?receive_id_type=...`.
    pub async fn merge_forward_messages(
        &self,
        config: &ImProviderConfig,
        message_ids: &[String],
        receive_id_type: &str,
        receive_id: &str,
    ) -> Result<SendResult> {
        let ids: Vec<&str> = message_ids
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if ids.is_empty() {
            return Err(BifrostError::Config(
                "at least one message_id is required for merge_forward".to_string(),
            ));
        }
        let base_url = Self::base_url(config);
        let url = format!(
            "{base_url}/im/v1/messages/merge_forward?receive_id_type={}",
            urlencoding::encode(receive_id_type.trim())
        );
        self.post_forward_request(
            config,
            &url,
            &json!({
                "receive_id": receive_id.trim(),
                "message_id_list": ids,
            }),
            "merge_forward_messages",
        )
        .await
    }

    /// Forward an entire thread via
    /// `POST /open-apis/im/v1/threads/:thread_id/forward?receive_id_type=...`.
    pub async fn forward_thread(
        &self,
        config: &ImProviderConfig,
        thread_id: &str,
        receive_id_type: &str,
        receive_id: &str,
    ) -> Result<SendResult> {
        let thread_id = thread_id.trim();
        if thread_id.is_empty() {
            return Err(BifrostError::Config("thread_id is required".to_string()));
        }
        let base_url = Self::base_url(config);
        let url = format!(
            "{base_url}/im/v1/threads/{}/forward?receive_id_type={}",
            urlencoding::encode(thread_id),
            urlencoding::encode(receive_id_type.trim())
        );
        self.post_forward_request(
            config,
            &url,
            &json!({ "receive_id": receive_id.trim() }),
            "forward_thread",
        )
        .await
    }

    async fn post_forward_request(
        &self,
        config: &ImProviderConfig,
        url: &str,
        payload: &Value,
        operation: &str,
    ) -> Result<SendResult> {
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let resp = self
            .http
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .json(payload)
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!("feishu {operation} request failed: {error}"))
            })?;
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!("feishu {operation} response parse failed: {error}"))
        })?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or_default();
        if code != 0 {
            let msg = body.get("msg").and_then(Value::as_str).unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "feishu {operation} failed: code={code}, msg={msg}"
            )));
        }
        let message_id = body
            .pointer("/data/message_id")
            .or_else(|| body.pointer("/data/message/message_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let thread_id = body
            .pointer("/data/thread_id")
            .or_else(|| body.pointer("/data/message/thread_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        Ok(SendResult {
            message_id,
            request_id: None,
            thread_id,
        })
    }
}

pub(crate) fn is_self_bot_reaction(item: &FeishuReactionItem, app_id: Option<&str>) -> bool {
    let is_app = item
        .operator_type
        .as_deref()
        .is_some_and(|op| op.eq_ignore_ascii_case("app"));
    if !is_app {
        return false;
    }
    match (app_id, item.operator_id.as_deref()) {
        (Some(expected), Some(actual)) if !actual.is_empty() => actual == expected,
        _ => true,
    }
}

fn parse_reaction_item(value: &Value) -> Option<FeishuReactionItem> {
    let reaction_id = value
        .get("reaction_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let emoji_type = value
        .pointer("/reaction_type/emoji_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let operator_id = value
        .pointer("/operator/operator_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let operator_type = value
        .pointer("/operator/operator_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let action_time = value
        .get("action_time")
        .and_then(|v| {
            v.as_str()
                .map(ToString::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .filter(|s| !s.trim().is_empty());
    Some(FeishuReactionItem {
        reaction_id,
        emoji_type,
        operator_id,
        operator_type,
        action_time,
    })
}

pub(super) fn normalize_recalled_event(
    raw: &Value,
    header: &Value,
    event_id: String,
    provider_id: &str,
) -> Option<ImEvent> {
    let event = raw.get("event")?;
    let message_id = json_non_empty_string(event.get("message_id"))?;
    let chat_id = json_non_empty_string(event.get("chat_id"));
    let chat_type = json_non_empty_string(event.get("chat_type"));
    let recall_type = json_non_empty_string(event.get("recall_type"));
    let raw_bytes = raw.to_string();
    let digest_value = digest(&SHA256, raw_bytes.as_bytes());
    let detail = recall_type
        .as_deref()
        .map(|rt| format!(" (type={rt})"))
        .unwrap_or_default();
    Some(ImEvent {
        event_id,
        provider_id: provider_id.to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: MESSAGE_RECALLED_EVENT_TYPE.to_string(),
        source: ImEventSource {
            chat_id,
            chat_type,
            user_id: None,
            user_name: None,
            sender_type: None,
            message_id: Some(message_id.clone()),
        },
        message: Some(ImEventMessage {
            text: format!("[消息已撤回] message_id=`{message_id}`{detail}"),
            raw_type: Some("recalled".to_string()),
            raw_content: Some(event.clone()),
            parent_id: Some(message_id),
            create_time: header
                .get("create_time")
                .and_then(json_u64_from_string_or_number),
            ..Default::default()
        }),
        received_at: current_timestamp_ms(),
        raw_digest: Some(format!("sha256:{}", hex_encode(digest_value.as_ref()))),
    })
}

pub(super) fn normalize_reaction_deleted_event(
    raw: &Value,
    header: &Value,
    event_id: String,
    provider_id: &str,
) -> Option<ImEvent> {
    let event = raw.get("event")?;
    if event
        .get("operator_type")
        .and_then(Value::as_str)
        .is_some_and(|op| !op.eq_ignore_ascii_case("user"))
    {
        return None;
    }
    let message_id = json_non_empty_string(event.get("message_id"))?;
    let emoji_type = event
        .pointer("/reaction_type/emoji_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())?
        .to_string();
    let user_open_id = extract_comment_user_open_id(event.get("user_id"))?;
    let raw_bytes = raw.to_string();
    let digest_value = digest(&SHA256, raw_bytes.as_bytes());
    Some(ImEvent {
        event_id,
        provider_id: provider_id.to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: MESSAGE_REACTION_DELETED_EVENT_TYPE.to_string(),
        source: ImEventSource {
            chat_id: None,
            chat_type: None,
            user_id: Some(user_open_id),
            user_name: None,
            sender_type: Some("user".to_string()),
            message_id: Some(message_id.clone()),
        },
        message: Some(ImEventMessage {
            text: format!("[用户取消表情回应] 对消息 `{message_id}` 移除了表情 `{emoji_type}`"),
            raw_type: Some("reaction_deleted".to_string()),
            raw_content: Some(event.clone()),
            parent_id: Some(message_id),
            create_time: header
                .get("create_time")
                .and_then(json_u64_from_string_or_number),
            ..Default::default()
        }),
        received_at: current_timestamp_ms(),
        raw_digest: Some(format!("sha256:{}", hex_encode(digest_value.as_ref()))),
    })
}

pub(super) fn normalize_chat_updated_event(
    raw: &Value,
    header: &Value,
    event_id: String,
    provider_id: &str,
) -> Option<ImEvent> {
    let event = raw.get("event")?;
    let chat_id = json_non_empty_string(event.get("chat_id"))?;
    let operator_open_id = extract_comment_user_open_id(event.get("operator_id"))
        .or_else(|| extract_comment_user_open_id(event.pointer("/operator/operator_id")));
    let new_name = event
        .pointer("/after_change/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let summary = match new_name {
        Some(name) => format!("[群信息变更] chat_id=`{chat_id}` 新群名=`{name}`"),
        None => format!("[群信息变更] chat_id=`{chat_id}`"),
    };
    let raw_bytes = raw.to_string();
    let digest_value = digest(&SHA256, raw_bytes.as_bytes());
    Some(ImEvent {
        event_id,
        provider_id: provider_id.to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: CHAT_UPDATED_EVENT_TYPE.to_string(),
        source: ImEventSource {
            chat_id: Some(chat_id),
            chat_type: Some("group".to_string()),
            user_id: operator_open_id,
            user_name: None,
            sender_type: Some("user".to_string()),
            message_id: None,
        },
        message: Some(ImEventMessage {
            text: summary,
            raw_type: Some("chat_updated".to_string()),
            raw_content: Some(event.clone()),
            create_time: header
                .get("create_time")
                .and_then(json_u64_from_string_or_number),
            ..Default::default()
        }),
        received_at: current_timestamp_ms(),
        raw_digest: Some(format!("sha256:{}", hex_encode(digest_value.as_ref()))),
    })
}

#[cfg(test)]
#[path = "message_ops_tests.rs"]
mod tests;
