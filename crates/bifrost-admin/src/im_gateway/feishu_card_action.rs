use std::sync::OnceLock;
use std::time::Duration;

use dashmap::DashMap;
use ring::digest::{digest, SHA256};
use ring::hmac;
use serde::Deserialize;
use tracing::{debug, error, warn};

use crate::im_gateway::external_cli::{
    parse_external_cli_effort_slash_command, parse_external_cli_model_slash_command,
    parse_external_cli_resume_slash_command, ExternalCliEffortSlashCommand,
    ExternalCliModelSlashCommand, ExternalCliResumeSlashCommand,
};
use crate::im_gateway::provider::EventSink;
use crate::im_gateway::types::{ImEvent, ImEventMessage, ImEventSource, ImProviderType};

const SLASH_CHOICE_ACTION: &str = "slash_choice";
const MAX_BUTTON_LABEL_CHARS: usize = 100;
const CARD_SIG_HEX_LEN: usize = 32; // 128-bit truncated HMAC-SHA256
const MAX_CHOICE_SUMMARY_CACHE_ENTRIES: usize = 512;
pub(crate) const FEISHU_CHOICE_CARD_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FeishuChoiceCardBinding {
    pub provider_id: String,
    pub chat_id: String,
    pub chat_type: String,
    pub user_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FeishuChoiceCardOption {
    pub label: String,
    pub command: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FeishuQuickActionButton {
    pub label: String,
    pub command: String,
    pub danger: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardActionReject {
    UnauthorizedOperator,
    Expired,
    InvalidSignature,
    ContextMismatch(String),
    UnsupportedCommand,
    InvalidPayload(String),
}

impl CardActionReject {
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::UnauthorizedOperator => "card action user binding mismatch".to_string(),
            Self::Expired => "card action has expired".to_string(),
            Self::InvalidSignature => "card action signature verification failed".to_string(),
            Self::ContextMismatch(reason) => reason.clone(),
            Self::UnsupportedCommand => "card action command is not allowed".to_string(),
            Self::InvalidPayload(reason) => reason.clone(),
        }
    }

    pub(crate) fn toast_response(&self) -> serde_json::Value {
        let (toast_type, content) = match self {
            Self::UnauthorizedOperator => ("warning", "仅卡片发起人可操作此卡片"),
            Self::Expired => ("warning", "该操作卡片已过期，请重新触发"),
            Self::InvalidSignature => ("error", "卡片签名校验失败，请重新发起操作"),
            Self::ContextMismatch(_) => ("error", "卡片上下文不匹配，请重新发起"),
            Self::UnsupportedCommand => ("error", "不支持的卡片快捷指令"),
            Self::InvalidPayload(_) => ("error", "无效的卡片回调数据"),
        };
        build_card_toast_response(toast_type, content)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SlashChoiceValue {
    bifrost_action: String,
    provider_id: String,
    chat_id: String,
    chat_type: String,
    user_id: String,
    command: String,
    expires_at_ms: u64,
    #[serde(default)]
    ephemeral: bool,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    sig: Option<String>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ChoiceSummaryCacheKey {
    provider_id: String,
    user_id: String,
    chat_id: String,
    expires_at_ms: u64,
}

static CHOICE_SUMMARY_CACHE: OnceLock<DashMap<ChoiceSummaryCacheKey, (String, u64)>> =
    OnceLock::new();

fn choice_summary_cache() -> &'static DashMap<ChoiceSummaryCacheKey, (String, u64)> {
    CHOICE_SUMMARY_CACHE.get_or_init(DashMap::new)
}

fn cache_choice_summary(binding: &FeishuChoiceCardBinding, expires_at_ms: u64, markdown: &str) {
    let cache = choice_summary_cache();
    let now_ms = super::current_timestamp_ms();
    if cache.len() >= MAX_CHOICE_SUMMARY_CACHE_ENTRIES {
        cache.retain(|_, (_, exp)| *exp > now_ms);
        if cache.len() >= MAX_CHOICE_SUMMARY_CACHE_ENTRIES {
            if let Some(first_key) = cache.iter().next().map(|entry| entry.key().clone()) {
                cache.remove(&first_key);
            }
        }
    }
    cache.insert(
        ChoiceSummaryCacheKey {
            provider_id: binding.provider_id.clone(),
            user_id: binding.user_id.clone(),
            chat_id: binding.chat_id.clone(),
            expires_at_ms,
        },
        (markdown.to_string(), expires_at_ms),
    );
}

fn take_cached_choice_summary(value: &SlashChoiceValue) -> Option<String> {
    let key = ChoiceSummaryCacheKey {
        provider_id: value.provider_id.clone(),
        user_id: value.user_id.clone(),
        chat_id: value.chat_id.clone(),
        expires_at_ms: value.expires_at_ms,
    };
    choice_summary_cache()
        .remove(&key)
        .map(|(_, (markdown, _))| markdown)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compute_card_action_signature(
    signing_secret: &str,
    provider_id: &str,
    chat_id: &str,
    chat_type: &str,
    user_id: &str,
    command: &str,
    expires_at_ms: u64,
    ephemeral: bool,
    label: Option<&str>,
) -> String {
    let key_material = digest(
        &SHA256,
        format!("bifrost-card-action-v1:{signing_secret}").as_bytes(),
    );
    let key = hmac::Key::new(hmac::HMAC_SHA256, key_material.as_ref());
    let canonical = format!(
        "{SLASH_CHOICE_ACTION}\n{provider_id}\n{chat_id}\n{chat_type}\n{user_id}\n{command}\n{expires_at_ms}\n{}\n{}",
        if ephemeral { "1" } else { "0" },
        label.map(str::trim).unwrap_or("")
    );
    let tag = hmac::sign(&key, canonical.as_bytes());
    let mut hex = String::with_capacity(CARD_SIG_HEX_LEN);
    for byte in &tag.as_ref()[..CARD_SIG_HEX_LEN / 2] {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn verify_card_action_signature(signing_secret: &str, value: &SlashChoiceValue) -> bool {
    let Some(provided) = value
        .sig
        .as_deref()
        .map(str::trim)
        .filter(|sig| sig.len() == CARD_SIG_HEX_LEN)
    else {
        return false;
    };
    let expected = compute_card_action_signature(
        signing_secret,
        &value.provider_id,
        &value.chat_id,
        &value.chat_type,
        &value.user_id,
        &value.command,
        value.expires_at_ms,
        value.ephemeral,
        value.label.as_deref(),
    );
    constant_time_eq(provided.as_bytes(), expected.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(crate) fn build_feishu_signed_button_value(
    binding: &FeishuChoiceCardBinding,
    command: &str,
    expires_at_ms: u64,
    ephemeral: bool,
    label: Option<&str>,
    signing_secret: Option<&str>,
) -> serde_json::Value {
    build_action_payload_json(
        binding,
        command,
        expires_at_ms,
        ephemeral,
        label,
        signing_secret,
    )
}

fn build_action_payload_json(
    binding: &FeishuChoiceCardBinding,
    command: &str,
    expires_at_ms: u64,
    ephemeral: bool,
    label: Option<&str>,
    signing_secret: Option<&str>,
) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "bifrostAction": SLASH_CHOICE_ACTION,
        "providerId": binding.provider_id,
        "chatId": binding.chat_id,
        "chatType": binding.chat_type,
        "userId": binding.user_id,
        "command": command,
        "expiresAtMs": expires_at_ms,
    });
    if ephemeral {
        payload["ephemeral"] = serde_json::Value::Bool(true);
    }
    let clean_label = label.map(str::trim).filter(|v| !v.is_empty());
    if let Some(label) = clean_label {
        payload["label"] = serde_json::Value::String(label.to_string());
    }
    if let Some(secret) = signing_secret.map(str::trim).filter(|s| !s.is_empty()) {
        let sig = compute_card_action_signature(
            secret,
            &binding.provider_id,
            &binding.chat_id,
            &binding.chat_type,
            &binding.user_id,
            command,
            expires_at_ms,
            ephemeral,
            clean_label,
        );
        payload["sig"] = serde_json::Value::String(sig);
    }
    payload
}

#[cfg(test)]
pub(crate) fn build_feishu_choice_card(
    markdown: &str,
    binding: &FeishuChoiceCardBinding,
    options: &[FeishuChoiceCardOption],
    now_ms: u64,
) -> serde_json::Value {
    build_feishu_choice_card_with_options(markdown, binding, options, now_ms, false, None)
}

pub(crate) fn build_feishu_choice_card_with_options(
    markdown: &str,
    binding: &FeishuChoiceCardBinding,
    options: &[FeishuChoiceCardOption],
    now_ms: u64,
    ephemeral: bool,
    signing_secret: Option<&str>,
) -> serde_json::Value {
    let expires_at_ms = now_ms.saturating_add(FEISHU_CHOICE_CARD_TTL.as_millis() as u64);
    if !ephemeral {
        cache_choice_summary(binding, expires_at_ms, markdown);
    }
    let mut elements = vec![serde_json::json!({
        "tag": "markdown",
        "content": crate::im_gateway::markdown_converter::convert_to_feishu_markdown(markdown),
        "element_id": "choice_summary"
    })];

    // Each option carries the full slash-choice binding serialized into its
    // string `value`. Feishu `select_static` option values must be unique
    // strings, and the distinct per-option `command` guarantees uniqueness.
    let select_options = options
        .iter()
        .map(|option| {
            let label = normalize_button_label(&option.label);
            let value = build_action_payload_json(
                binding,
                &option.command,
                expires_at_ms,
                ephemeral,
                Some(&label),
                signing_secret,
            )
            .to_string();
            serde_json::json!({
                "text": {
                    "tag": "plain_text",
                    "content": label
                },
                "value": value
            })
        })
        .collect::<Vec<_>>();

    elements.push(serde_json::json!({
        "tag": "select_static",
        "element_id": "choice_select",
        "width": "fill",
        "placeholder": {
            "tag": "plain_text",
            "content": "请选择…"
        },
        "behaviors": [{
            "type": "callback",
            "value": {
                "bifrostAction": SLASH_CHOICE_ACTION
            }
        }],
        "options": select_options
    }));

    serde_json::json!({
        "schema": "2.0",
        "config": {
            "width_mode": "default",
            "update_multi": true
        },
        "body": {
            "elements": elements
        }
    })
}

/// Build a compact Card JSON 2.0 `column_set` quick-action button bar suitable
/// for appending at the bottom of progress cards or welcome cards.
pub(crate) fn build_feishu_quick_action_bar(
    element_id: &str,
    binding: &FeishuChoiceCardBinding,
    buttons: &[FeishuQuickActionButton],
    now_ms: u64,
    signing_secret: Option<&str>,
) -> Option<serde_json::Value> {
    if buttons.is_empty() {
        return None;
    }
    let expires_at_ms = now_ms.saturating_add(FEISHU_CHOICE_CARD_TTL.as_millis() as u64);
    let columns: Vec<serde_json::Value> = buttons
        .iter()
        .filter(|button| is_allowed_choice_command(&button.command))
        .enumerate()
        .map(|(index, button)| {
            let label = normalize_button_label(&button.label);
            let value = build_action_payload_json(
                binding,
                &button.command,
                expires_at_ms,
                false,
                Some(&label),
                signing_secret,
            );
            let button_type = if button.danger {
                "danger_text"
            } else {
                "default"
            };
            serde_json::json!({
                "tag": "column",
                "width": "auto",
                "vertical_align": "center",
                "elements": [{
                    "tag": "button",
                    "element_id": format!("{element_id}_btn_{index}"),
                    "text": {
                        "tag": "plain_text",
                        "content": label
                    },
                    "type": button_type,
                    "size": "small",
                    "behaviors": [{
                        "type": "callback",
                        "value": value
                    }]
                }]
            })
        })
        .collect();
    if columns.is_empty() {
        return None;
    }
    Some(serde_json::json!({
        "tag": "column_set",
        "element_id": element_id,
        "flex_mode": "none",
        "horizontal_spacing": "8px",
        "horizontal_align": "left",
        "columns": columns
    }))
}

pub(crate) fn build_card_toast_response(toast_type: &str, content: &str) -> serde_json::Value {
    serde_json::json!({
        "toast": {
            "type": toast_type,
            "content": content
        }
    })
}

fn toast_for_accepted_command(command: &str, label: Option<&str>) -> (&'static str, String) {
    let mut parts = command.split_whitespace();
    let name = parts.next().unwrap_or_default().to_ascii_lowercase();
    let arg = parts.next();
    match (name.as_str(), arg) {
        ("/stop", None) | ("/task_stop", Some(_)) => ("info", "已发送停止指令".to_string()),
        ("/status", None) => ("info", "正在查询当前状态…".to_string()),
        ("/help", None) => ("info", "正在打开帮助…".to_string()),
        ("/pwd", None) => ("info", "正在查询当前工作目录…".to_string()),
        ("/q", None) => ("info", "正在查看排队消息…".to_string()),
        ("/tasks", None) => ("info", "正在查询任务列表…".to_string()),
        ("/schedules", None) => ("info", "正在查询定时任务…".to_string()),
        ("/clear", None) | ("/reset", None) => ("success", "正在重置当前会话…".to_string()),
        ("/model", None) => ("info", "正在打开模型选择…".to_string()),
        ("/model", Some(target)) => (
            "success",
            if target.eq_ignore_ascii_case("clear") {
                "正在恢复默认模型…".to_string()
            } else {
                format!("正在切换模型至 {target}…")
            },
        ),
        ("/effort", None) => ("info", "正在打开思考强度选择…".to_string()),
        ("/effort", Some(target)) => (
            "success",
            if target.eq_ignore_ascii_case("clear") {
                "正在恢复默认思考强度…".to_string()
            } else {
                format!("正在切换思考强度至 {target}…")
            },
        ),
        ("/resume", None) => ("info", "正在打开会话列表…".to_string()),
        ("/resume", Some(target)) if target.eq_ignore_ascii_case("new") => {
            ("success", "正在开启新会话…".to_string())
        }
        ("/resume", Some(_)) => ("success", "正在恢复所选会话…".to_string()),
        ("/manager_choice", _) | ("/uir_answer", _) => {
            if let Some(label) = label.map(str::trim).filter(|v| !v.is_empty()) {
                ("success", format!("已提交选择：{label}"))
            } else {
                ("success", "已提交选择".to_string())
            }
        }
        ("/owner_approve", Some(_)) => {
            let decision = parts.next().unwrap_or_default();
            match decision {
                "once" => ("success", "已提交审批：允许本次".to_string()),
                "thread" => ("success", "已提交审批：本话题始终允许".to_string()),
                "always" => ("success", "已提交审批：始终允许".to_string()),
                "deny" => ("info", "已提交审批：拒绝该操作".to_string()),
                "deny_stop" => ("warning", "已拒绝并发送停止指令".to_string()),
                _ => ("info", "已提交审批决定".to_string()),
            }
        }
        ("/owner_grant_revoke", Some(_)) => ("info", "正在撤销该授权…".to_string()),
        ("/owner_session_stop", Some(_)) => ("warning", "已发送立即停止指令".to_string()),
        _ => ("info", "已收到操作指令".to_string()),
    }
}

fn build_accepted_card_callback_response(
    value: &SlashChoiceValue,
    is_select_static: bool,
) -> serde_json::Value {
    if value.command.starts_with("/plugin_decide ")
        || value.command.starts_with("/plugin_confirm ")
        || value.command.starts_with("/plugin_cancel ")
    {
        return build_card_toast_response("info", "已收到，等待权限校验");
    }
    let (toast_type, toast_content) =
        toast_for_accepted_command(&value.command, value.label.as_deref());
    let mut response = build_card_toast_response(toast_type, &toast_content);
    // For persistent (non-ephemeral) dropdown choice cards, synchronously settle
    // the card inside the 3-second WS callback response so the user sees instant
    // visual confirmation without waiting for an extra PATCH round-trip.
    if is_select_static && !value.ephemeral {
        if let (Some(summary), Some(label)) = (
            take_cached_choice_summary(value),
            value
                .label
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty()),
        ) {
            let settled_card = build_feishu_choice_card_settled(&summary, label);
            response["card"] = serde_json::json!({
                "type": "raw",
                "data": settled_card
            });
        }
    }
    response
}

pub(crate) fn is_ephemeral_card_callback_event(event: &ImEvent) -> bool {
    let Some(message) = event.message.as_ref() else {
        return false;
    };
    if message.raw_type.as_deref() != Some("interactive_callback") {
        return false;
    }
    let Some(raw_content) = message.raw_content.as_ref() else {
        return false;
    };
    if let Some(flag) = raw_content
        .get("ephemeral")
        .and_then(serde_json::Value::as_bool)
    {
        return flag;
    }
    if let Some(raw_str) = raw_content.as_str() {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw_str) {
            return parsed
                .get("ephemeral")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
        }
    }
    false
}

#[allow(dead_code)]
pub(super) fn handle_ws_message(text: &str, provider_id: &str, sink: &EventSink) {
    let _ = handle_ws_message_with_response(text, provider_id, None, sink);
}

/// Process a decoded Feishu WebSocket text payload and return an optional
/// synchronous callback response body (used for `card.action.trigger` Toast /
/// synchronous Card JSON 2.0 updates).
pub(super) fn handle_ws_message_with_response(
    text: &str,
    provider_id: &str,
    signing_secret: Option<&str>,
    sink: &EventSink,
) -> Option<serde_json::Value> {
    let parsed: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(error) => {
            warn!(provider_id, error = %error, "failed to parse feishu ws message");
            return None;
        }
    };

    if parsed
        .get("type")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|message_type| matches!(message_type, "pong" | "heartbeat"))
    {
        debug!(provider_id, "received feishu protocol heartbeat");
        return None;
    }

    let (normalized, card_response) = match normalize_feishu_card_action_detailed(
        &parsed,
        provider_id,
        super::current_timestamp_ms(),
        signing_secret,
    ) {
        Ok(Some((event, response))) => (Some(event), Some(response)),
        Ok(None) => (super::normalize_feishu_event(&parsed, provider_id), None),
        Err(reject) => {
            warn!(
                provider_id,
                reason = %reject.reason(),
                "rejecting invalid feishu card action"
            );
            return Some(reject.toast_response());
        }
    };

    if let Some(event) = normalized {
        let lifecycle =
            event.event_type == crate::im_gateway::feishu_group_permission::BOT_JOINED_EVENT_TYPE;
        let result = if lifecycle {
            sink.persist_and_send(event)
                .map_err(|error| error.to_string())
        } else {
            sink.send(event).map_err(|error| error.to_string())
        };
        if let Err(error) = result {
            error!(
                provider_id,
                error = %error,
                "failed to send event to sink, receiver may be dropped"
            );
        }
    }

    card_response
}

pub(crate) fn build_feishu_choice_card_settled(
    markdown: &str,
    selected_label: &str,
) -> serde_json::Value {
    let summary = crate::im_gateway::markdown_converter::convert_to_feishu_markdown(markdown);
    let settled = format!("{summary}\n\n✅ 已选择：**{}**", selected_label.trim());
    serde_json::json!({
        "schema": "2.0",
        "config": {
            "width_mode": "default",
            "update_multi": true
        },
        "body": {
            "elements": [{
                "tag": "markdown",
                "content": settled,
                "element_id": "choice_summary"
            }]
        }
    })
}

pub(crate) fn normalize_feishu_card_action(
    raw: &serde_json::Value,
    provider_id: &str,
    now_ms: u64,
) -> Result<Option<ImEvent>, String> {
    normalize_feishu_card_action_detailed(raw, provider_id, now_ms, None)
        .map(|opt| opt.map(|(event, _)| event))
        .map_err(|reject| reject.reason())
}

pub(crate) fn normalize_feishu_card_action_detailed(
    raw: &serde_json::Value,
    provider_id: &str,
    now_ms: u64,
    signing_secret: Option<&str>,
) -> Result<Option<(ImEvent, serde_json::Value)>, CardActionReject> {
    let Some(event_type) = raw
        .get("header")
        .and_then(|header| header.get("event_type"))
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(None);
    };
    if event_type != "card.action.trigger" {
        return Ok(None);
    }

    let header = raw
        .get("header")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| CardActionReject::InvalidPayload("card action is missing header".into()))?;
    let event_id = non_empty_string(header.get("event_id")).ok_or_else(|| {
        CardActionReject::InvalidPayload("card action is missing header.event_id".into())
    })?;
    let event = raw
        .get("event")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| CardActionReject::InvalidPayload("card action is missing event".into()))?;
    let operator_id = event
        .get("operator")
        .and_then(|operator| operator.get("open_id"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CardActionReject::InvalidPayload("card action is missing event.operator.open_id".into())
        })?;
    let action = event
        .get("action")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            CardActionReject::InvalidPayload("card action is missing event.action".into())
        })?;
    let (value, raw_payload, is_select_static): (SlashChoiceValue, serde_json::Value, bool) =
        match action.get("tag").and_then(serde_json::Value::as_str) {
            Some("select_static") => {
                let option = action
                    .get("option")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| {
                        CardActionReject::InvalidPayload(
                            "card action is missing event.action.option".into(),
                        )
                    })?;
                let parsed: SlashChoiceValue = serde_json::from_str(option).map_err(|error| {
                    CardActionReject::InvalidPayload(format!("invalid card action option: {error}"))
                })?;
                (parsed, serde_json::Value::String(option.to_string()), true)
            }
            Some("button") => {
                let raw_value = action.get("value").cloned().ok_or_else(|| {
                    CardActionReject::InvalidPayload(
                        "card action is missing event.action.value".into(),
                    )
                })?;
                let parsed: SlashChoiceValue =
                    serde_json::from_value(raw_value.clone()).map_err(|error| {
                        CardActionReject::InvalidPayload(format!(
                            "invalid card action value: {error}"
                        ))
                    })?;
                (parsed, raw_value, false)
            }
            _ => {
                return Err(CardActionReject::InvalidPayload(
                    "card action does not originate from a select_static or button".into(),
                ));
            }
        };
    let context = event
        .get("context")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            CardActionReject::InvalidPayload("card action is missing event.context".into())
        })?;
    let open_chat_id = non_empty_string(context.get("open_chat_id")).ok_or_else(|| {
        CardActionReject::InvalidPayload("card action is missing event.context.open_chat_id".into())
    })?;
    let open_message_id = non_empty_string(context.get("open_message_id")).ok_or_else(|| {
        CardActionReject::InvalidPayload(
            "card action is missing event.context.open_message_id".into(),
        )
    })?;

    validate_slash_choice_value(
        &value,
        provider_id,
        operator_id,
        &open_chat_id,
        now_ms,
        signing_secret,
    )?;
    let command = value.command.trim().to_string();
    let response = build_accepted_card_callback_response(&value, is_select_static);
    let raw_digest = raw_digest(raw);

    let normalized = ImEvent {
        event_id,
        provider_id: provider_id.to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some(open_chat_id),
            chat_type: Some(value.chat_type),
            user_id: Some(operator_id.to_string()),
            user_name: None,
            sender_type: Some("user".to_string()),
            message_id: None,
        },
        message: Some(ImEventMessage {
            text: command,
            raw_type: Some("interactive_callback".to_string()),
            raw_content: Some(raw_payload),
            parent_id: Some(open_message_id),
            ..ImEventMessage::default()
        }),
        received_at: now_ms,
        raw_digest: Some(raw_digest),
    };
    Ok(Some((normalized, response)))
}

pub(crate) fn plugin_decision(event: &ImEvent, secret: Option<&str>, now: u64) -> Option<String> {
    let msg = event.message.as_ref()?;
    let raw: SlashChoiceValue = serde_json::from_value(msg.raw_content.clone()?).ok()?;
    validate_slash_choice_value(
        &raw,
        &event.provider_id,
        event.source.user_id.as_deref()?,
        event.source.chat_id.as_deref()?,
        now,
        secret,
    )
    .ok()?;
    if msg.raw_type.as_deref() != Some("interactive_callback") || raw.command != msg.text {
        return None;
    }
    raw.command
        .strip_prefix("/plugin_decide ")
        .map(str::to_owned)
}

pub(crate) fn plugin_proposal_decision(
    event: &ImEvent,
    secret: Option<&str>,
    now: u64,
) -> Option<(bool, String)> {
    let msg = event.message.as_ref()?;
    let raw: SlashChoiceValue = serde_json::from_value(msg.raw_content.clone()?).ok()?;
    validate_slash_choice_value(
        &raw,
        &event.provider_id,
        event.source.user_id.as_deref()?,
        event.source.chat_id.as_deref()?,
        now,
        secret,
    )
    .ok()?;
    if msg.raw_type.as_deref() != Some("interactive_callback") || raw.command != msg.text {
        return None;
    }
    if let Some(id) = raw.command.strip_prefix("/plugin_confirm ") {
        return crate::plugins::proposal::is_proposal_id(id).then(|| (true, id.to_owned()));
    }
    if let Some(id) = raw.command.strip_prefix("/plugin_cancel ") {
        return crate::plugins::proposal::is_proposal_id(id).then(|| (false, id.to_owned()));
    }
    None
}

fn validate_slash_choice_value(
    value: &SlashChoiceValue,
    provider_id: &str,
    operator_id: &str,
    open_chat_id: &str,
    now_ms: u64,
    signing_secret: Option<&str>,
) -> Result<(), CardActionReject> {
    if value.bifrost_action != SLASH_CHOICE_ACTION {
        return Err(CardActionReject::InvalidPayload(
            "unsupported card action".to_string(),
        ));
    }
    if let Some(secret) = signing_secret.map(str::trim).filter(|s| !s.is_empty()) {
        if !verify_card_action_signature(secret, value) {
            return Err(CardActionReject::InvalidSignature);
        }
    }
    if value.provider_id != provider_id {
        return Err(CardActionReject::ContextMismatch(
            "card action provider binding mismatch".to_string(),
        ));
    }
    if value.user_id != operator_id {
        return Err(CardActionReject::UnauthorizedOperator);
    }
    if !matches!(value.chat_type.as_str(), "p2p" | "group") {
        return Err(CardActionReject::ContextMismatch(
            "card action has unsupported chat type".to_string(),
        ));
    }
    // P2P choice cards sent via `receive_id_type="open_id"` (e.g. first
    // `bot.menu` click before `p2p_chat_id` is cached) bind `chat_id = ""`.
    // Require exact `chat_id` match for all group cards and all P2P cards with
    // a known `chat_id`.
    let open_id_p2p_card = value.chat_type == "p2p" && value.chat_id.is_empty();
    if !open_id_p2p_card && value.chat_id != open_chat_id {
        return Err(CardActionReject::ContextMismatch(
            "card action chat binding mismatch".to_string(),
        ));
    }
    if value.expires_at_ms <= now_ms {
        return Err(CardActionReject::Expired);
    }
    // Never permit these verbs through the public choice card builder.
    if let Some(key) = value.command.strip_prefix("/plugin_decide ") {
        if signing_secret.is_some_and(|s| !s.trim().is_empty())
            && value.chat_type == "p2p"
            && !value.chat_id.is_empty()
            && crate::plugins::access::channel::code(key)
        {
            return Ok(());
        }
        return Err(CardActionReject::UnsupportedCommand);
    }
    if let Some(id) = value
        .command
        .strip_prefix("/plugin_confirm ")
        .or_else(|| value.command.strip_prefix("/plugin_cancel "))
    {
        if signing_secret.is_some_and(|s| !s.trim().is_empty())
            && value.chat_type == "p2p"
            && !value.chat_id.is_empty()
            && crate::plugins::proposal::is_proposal_id(id)
        {
            return Ok(());
        }
        return Err(CardActionReject::UnsupportedCommand);
    }
    if !is_allowed_choice_command(&value.command) {
        return Err(CardActionReject::UnsupportedCommand);
    }
    Ok(())
}

fn is_valid_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
}

pub(crate) fn is_allowed_choice_command(command: &str) -> bool {
    let mut parts = command.split_whitespace();
    let Some(name) = parts.next() else {
        return false;
    };
    let Some(argument) = parts.next() else {
        return matches!(
            name.to_ascii_lowercase().as_str(),
            "/stop"
                | "/status"
                | "/help"
                | "/model"
                | "/effort"
                | "/resume"
                | "/clear"
                | "/reset"
                | "/pwd"
                | "/q"
                | "/tasks"
                | "/schedules"
        );
    };
    if let Some(third) = parts.next() {
        if parts.next().is_some() {
            return false;
        }
        if name.eq_ignore_ascii_case("/manager_choice") || name.eq_ignore_ascii_case("/uir_answer")
        {
            let valid_index = third.parse::<usize>().is_ok_and(|idx| idx < 20);
            return is_valid_safe_id(argument) && valid_index;
        }
        if name.eq_ignore_ascii_case("/owner_approve") {
            let valid_decision = matches!(
                third.to_ascii_lowercase().as_str(),
                "once" | "thread" | "always" | "deny" | "deny_stop"
            );
            return is_valid_safe_id(argument) && valid_decision;
        }
        return false;
    }

    if name.eq_ignore_ascii_case("/task_stop")
        || name.eq_ignore_ascii_case("/owner_grant_revoke")
        || name.eq_ignore_ascii_case("/owner_session_stop")
    {
        return is_valid_safe_id(argument);
    }
    if name.eq_ignore_ascii_case("/resume") {
        return matches!(
            parse_external_cli_resume_slash_command(command),
            Some(Ok(
                ExternalCliResumeSlashCommand::Pick(_) | ExternalCliResumeSlashCommand::New
            ))
        );
    }
    if name.eq_ignore_ascii_case("/model") {
        return matches!(
            parse_external_cli_model_slash_command(command),
            Some(Ok(ExternalCliModelSlashCommand::Set(_)))
        ) || (argument.eq_ignore_ascii_case("clear")
            && matches!(
                parse_external_cli_model_slash_command(command),
                Some(Ok(ExternalCliModelSlashCommand::Clear))
            ));
    }
    if name.eq_ignore_ascii_case("/effort") {
        return matches!(
            parse_external_cli_effort_slash_command(command),
            Some(Ok(ExternalCliEffortSlashCommand::Set(_)))
        ) || (argument.eq_ignore_ascii_case("clear")
            && matches!(
                parse_external_cli_effort_slash_command(command),
                Some(Ok(ExternalCliEffortSlashCommand::Clear))
            ));
    }
    false
}

fn normalize_button_label(label: &str) -> String {
    let normalized = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= MAX_BUTTON_LABEL_CHARS {
        return normalized;
    }
    let mut truncated = normalized
        .chars()
        .take(MAX_BUTTON_LABEL_CHARS.saturating_sub(3))
        .collect::<String>();
    truncated.push_str("...");
    truncated
}

fn non_empty_string(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn raw_digest(raw: &serde_json::Value) -> String {
    let digest = digest(&SHA256, raw.to_string().as_bytes());
    let mut output = String::with_capacity(digest.as_ref().len() * 2 + 7);
    output.push_str("sha256:");
    for byte in digest.as_ref() {
        use std::fmt::Write;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn binding(chat_type: &str) -> FeishuChoiceCardBinding {
        FeishuChoiceCardBinding {
            provider_id: "feishu-main".to_string(),
            chat_id: "oc_chat".to_string(),
            chat_type: chat_type.to_string(),
            user_id: "ou_owner".to_string(),
        }
    }

    fn card_action(
        action: serde_json::Value,
        operator_id: &str,
        chat_id: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "evt_click_1",
                "event_type": "card.action.trigger",
                "create_time": "1710000000000"
            },
            "event": {
                "operator": {
                    "open_id": operator_id
                },
                "action": action,
                "context": {
                    "open_message_id": "om_card",
                    "open_chat_id": chat_id
                }
            }
        })
    }

    fn binding_value_string(command: &str, chat_type: &str, expires_at_ms: u64) -> String {
        serde_json::json!({
            "bifrostAction": "slash_choice",
            "providerId": "feishu-main",
            "chatId": "oc_chat",
            "chatType": chat_type,
            "userId": "ou_owner",
            "command": command,
            "expiresAtMs": expires_at_ms
        })
        .to_string()
    }

    fn callback(command: &str, chat_type: &str, expires_at_ms: u64) -> serde_json::Value {
        select_callback(
            &binding_value_string(command, chat_type, expires_at_ms),
            "ou_owner",
            "oc_chat",
        )
    }

    fn select_callback(option: &str, operator_id: &str, chat_id: &str) -> serde_json::Value {
        card_action(
            serde_json::json!({
                "tag": "select_static",
                "option": option,
                "value": { "bifrostAction": "slash_choice" }
            }),
            operator_id,
            chat_id,
        )
    }

    fn button_callback(
        command: &str,
        chat_type: &str,
        expires_at_ms: u64,
        operator_id: &str,
        chat_id: &str,
    ) -> serde_json::Value {
        card_action(
            serde_json::json!({
                "tag": "button",
                "value": {
                    "bifrostAction": "slash_choice",
                    "providerId": "feishu-main",
                    "chatId": "oc_chat",
                    "chatType": chat_type,
                    "userId": "ou_owner",
                    "command": command,
                    "expiresAtMs": expires_at_ms
                }
            }),
            operator_id,
            chat_id,
        )
    }

    #[test]
    fn feishu_choice_card_builds_select_static_dropdown() {
        let mut options = (0..5)
            .map(|index| FeishuChoiceCardOption {
                label: format!("Option {index}"),
                command: format!("/model model-{index}"),
            })
            .collect::<Vec<_>>();
        options[4].label = format!("  {}\n{}", "模型".repeat(60), "尾部");
        let card = build_feishu_choice_card("请选择模型", &binding("p2p"), &options, 1_000);

        assert_eq!(card["schema"], "2.0");
        assert!(card.get("header").is_none());
        let elements = card["body"]["elements"].as_array().unwrap();
        assert_eq!(elements.len(), 2);
        assert_eq!(elements[0]["tag"], "markdown");
        let select = &elements[1];
        assert_eq!(select["tag"], "select_static");
        assert_eq!(select["element_id"], "choice_select");
        assert!(select["placeholder"]["content"].as_str().is_some());
        assert_eq!(select["behaviors"][0]["type"], "callback");

        let select_options = select["options"].as_array().unwrap();
        assert_eq!(select_options.len(), options.len());
        let mut seen_values = HashSet::new();
        for (index, option) in options.iter().enumerate() {
            let entry = &select_options[index];
            let label = entry["text"]["content"].as_str().unwrap();
            assert!(label.chars().count() <= MAX_BUTTON_LABEL_CHARS);
            assert!(!label.contains('\n'));
            if index < 4 {
                assert_eq!(label, option.label);
            } else {
                assert!(label.ends_with("..."));
            }
            let value = entry["value"].as_str().expect("option value is a string");
            assert!(
                seen_values.insert(value.to_string()),
                "option values unique"
            );
            let parsed: serde_json::Value = serde_json::from_str(value).unwrap();
            assert_eq!(parsed["command"], option.command);
            assert_eq!(parsed["bifrostAction"], "slash_choice");
            assert_eq!(
                parsed["expiresAtMs"],
                1_000 + FEISHU_CHOICE_CARD_TTL.as_millis() as u64
            );
        }
    }

    #[test]
    fn feishu_card_action_normalizes_authorized_group_and_p2p_clicks() {
        for (chat_type, command) in [
            ("p2p", "/resume 01234567-89ab"),
            ("p2p", "/resume new"),
            ("group", "/model gpt-5.4"),
            ("p2p", "/model clear"),
            ("group", "/effort xhigh"),
            ("p2p", "/effort clear"),
            ("p2p", "/stop"),
            ("p2p", "/status"),
            ("p2p", "/help"),
            ("p2p", "/model"),
            ("p2p", "/effort"),
            ("p2p", "/resume"),
            ("p2p", "/clear"),
            ("p2p", "/reset"),
            ("group", "/task_stop wt_abc123"),
        ] {
            let raw = callback(command, chat_type, 20_000);
            let event = normalize_feishu_card_action(&raw, "feishu-main", 10_000)
                .unwrap()
                .unwrap();
            assert_eq!(event.event_id, "evt_click_1");
            assert_eq!(event.event_type, "message.receive");
            assert_eq!(event.source.chat_id.as_deref(), Some("oc_chat"));
            assert_eq!(event.source.chat_type.as_deref(), Some(chat_type));
            assert_eq!(event.source.user_id.as_deref(), Some("ou_owner"));
            assert_eq!(event.source.message_id, None);
            assert_eq!(event.message.unwrap().text, command);
        }
    }

    #[test]
    fn feishu_card_action_normalizes_legacy_button_clicks() {
        let raw = button_callback("/effort high", "group", 20_000, "ou_owner", "oc_chat");
        let event = normalize_feishu_card_action(&raw, "feishu-main", 10_000)
            .unwrap()
            .unwrap();
        assert_eq!(event.message.unwrap().text, "/effort high");

        let expired = button_callback("/effort high", "group", 5_000, "ou_owner", "oc_chat");
        assert!(normalize_feishu_card_action(&expired, "feishu-main", 10_000).is_err());
    }

    #[test]
    fn feishu_card_action_rejects_unauthorized_expired_or_arbitrary_commands() {
        let valid_option = binding_value_string("/model gpt-5.4", "p2p", 20_000);
        let cases = [
            // wrong operator / wrong chat
            select_callback(&valid_option, "ou_intruder", "oc_chat"),
            select_callback(&valid_option, "ou_owner", "oc_other"),
            // expired
            select_callback(
                &binding_value_string("/model gpt-5.4", "p2p", 10_000),
                "ou_owner",
                "oc_chat",
            ),
            // forbidden / malformed commands
            select_callback(
                &binding_value_string("/stop now", "p2p", 20_000),
                "ou_owner",
                "oc_chat",
            ),
            select_callback(
                &binding_value_string("/model reset", "p2p", 20_000),
                "ou_owner",
                "oc_chat",
            ),
            select_callback(
                &binding_value_string("/effort auto", "p2p", 20_000),
                "ou_owner",
                "oc_chat",
            ),
            select_callback(
                &binding_value_string("/resume abc def", "p2p", 20_000),
                "ou_owner",
                "oc_chat",
            ),
            select_callback(
                &binding_value_string("/task_stop ../escape", "p2p", 20_000),
                "ou_owner",
                "oc_chat",
            ),
            // option payload is not valid JSON
            select_callback("not-json", "ou_owner", "oc_chat"),
            // missing option field entirely
            card_action(
                serde_json::json!({ "tag": "select_static" }),
                "ou_owner",
                "oc_chat",
            ),
            // unsupported action tag
            card_action(
                serde_json::json!({ "tag": "date_picker", "value": {} }),
                "ou_owner",
                "oc_chat",
            ),
        ];
        for raw in cases {
            assert!(
                normalize_feishu_card_action(&raw, "feishu-main", 10_000).is_err(),
                "unexpected accepted action: {raw}"
            );
        }

        assert!(normalize_feishu_card_action(
            &select_callback(&valid_option, "ou_owner", "oc_chat"),
            "feishu-other",
            10_000
        )
        .is_err());
        assert!(normalize_feishu_card_action(
            &serde_json::json!({
                "header": {"event_type": "im.message.receive_v1"}
            }),
            "feishu-main",
            10_000
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn feishu_card_action_hmac_signature_prevents_forgery_and_emits_toast_and_settled_card() {
        let secret = "super-secret-app-key";
        let now = super::super::current_timestamp_ms();
        let options = vec![FeishuChoiceCardOption {
            label: "Sonnet".to_string(),
            command: "/model sonnet".to_string(),
        }];
        let card = build_feishu_choice_card_with_options(
            "请选择模型",
            &binding("p2p"),
            &options,
            now,
            false,
            Some(secret),
        );
        let option_str = card["body"]["elements"][1]["options"][0]["value"]
            .as_str()
            .expect("signed option");

        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let sink = EventSink::from(sender);

        // 1. Valid signed callback returns Toast + synchronous settled Card JSON 2.0
        let raw_ok = select_callback(option_str, "ou_owner", "oc_chat");
        let resp = handle_ws_message_with_response(
            &raw_ok.to_string(),
            "feishu-main",
            Some(secret),
            &sink,
        )
        .expect("card callback response");
        assert_eq!(resp["toast"]["type"], "success");
        assert!(resp["toast"]["content"]
            .as_str()
            .unwrap()
            .contains("sonnet"));
        assert_eq!(resp["card"]["type"], "raw");
        assert_eq!(resp["card"]["data"]["schema"], "2.0");
        assert!(resp["card"]["data"]["body"]["elements"][0]["content"]
            .as_str()
            .unwrap()
            .contains("已选择：**Sonnet**"));
        let ev = events.try_recv().expect("dispatched event");
        assert_eq!(ev.message.as_ref().unwrap().text, "/model sonnet");
        assert!(!is_ephemeral_card_callback_event(&ev));

        // 2. Tampered command or tampered label fails HMAC signature check with error toast
        let mut tampered: serde_json::Value = serde_json::from_str(option_str).unwrap();
        tampered["command"] = serde_json::Value::String("/stop".to_string());
        let raw_tampered = select_callback(&tampered.to_string(), "ou_owner", "oc_chat");
        let resp_tampered = handle_ws_message_with_response(
            &raw_tampered.to_string(),
            "feishu-main",
            Some(secret),
            &sink,
        )
        .expect("tampered toast");
        assert_eq!(resp_tampered["toast"]["type"], "error");
        assert!(resp_tampered["toast"]["content"]
            .as_str()
            .unwrap()
            .contains("签名"));
        assert!(events.try_recv().is_err());

        let mut tampered_label: serde_json::Value = serde_json::from_str(option_str).unwrap();
        tampered_label["label"] = serde_json::Value::String("Forged Label".to_string());
        let raw_tampered_label =
            select_callback(&tampered_label.to_string(), "ou_owner", "oc_chat");
        let resp_tampered_label = handle_ws_message_with_response(
            &raw_tampered_label.to_string(),
            "feishu-main",
            Some(secret),
            &sink,
        )
        .expect("tampered label toast");
        assert_eq!(resp_tampered_label["toast"]["type"], "error");
        assert!(events.try_recv().is_err());

        // 3. Unauthorized operator gets friendly warning toast
        let raw_intruder = select_callback(option_str, "ou_intruder", "oc_chat");
        let resp_intruder = handle_ws_message_with_response(
            &raw_intruder.to_string(),
            "feishu-main",
            Some(secret),
            &sink,
        )
        .expect("intruder toast");
        assert_eq!(resp_intruder["toast"]["type"], "warning");
        assert!(resp_intruder["toast"]["content"]
            .as_str()
            .unwrap()
            .contains("发起人"));
        assert!(events.try_recv().is_err());

        // 4. Unsigned callback is rejected when secret is configured
        let raw_unsigned = callback("/model sonnet", "p2p", u64::MAX);
        let resp_unsigned = handle_ws_message_with_response(
            &raw_unsigned.to_string(),
            "feishu-main",
            Some(secret),
            &sink,
        )
        .expect("unsigned toast");
        assert_eq!(resp_unsigned["toast"]["type"], "error");
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn ephemeral_card_and_open_id_p2p_card_callbacks_are_supported() {
        let secret = "app-secret-2";
        // Ephemeral group card: returns toast ONLY (no settled card, caller deletes ephemeral)
        let eph_card = build_feishu_choice_card_with_options(
            "群内模型选择",
            &binding("group"),
            &[FeishuChoiceCardOption {
                label: "GPT".to_string(),
                command: "/model gpt-5.4".to_string(),
            }],
            1_000,
            true,
            Some(secret),
        );
        let eph_option = eph_card["body"]["elements"][1]["options"][0]["value"]
            .as_str()
            .unwrap();
        let (event, resp) = normalize_feishu_card_action_detailed(
            &select_callback(eph_option, "ou_owner", "oc_chat"),
            "feishu-main",
            2_000,
            Some(secret),
        )
        .unwrap()
        .unwrap();
        assert!(is_ephemeral_card_callback_event(&event));
        assert_eq!(resp["toast"]["type"], "success");
        assert!(resp.get("card").is_none());

        // P2P open_id fallback card (chat_id = "") matches real open_chat_id on click
        let p2p_binding = FeishuChoiceCardBinding {
            provider_id: "feishu-main".to_string(),
            chat_id: String::new(),
            chat_type: "p2p".to_string(),
            user_id: "ou_owner".to_string(),
        };
        let p2p_card = build_feishu_choice_card_with_options(
            "单聊菜单选择",
            &p2p_binding,
            &[FeishuChoiceCardOption {
                label: "High".to_string(),
                command: "/effort high".to_string(),
            }],
            1_000,
            false,
            Some(secret),
        );
        let p2p_option = p2p_card["body"]["elements"][1]["options"][0]["value"]
            .as_str()
            .unwrap();
        let (p2p_event, _) = normalize_feishu_card_action_detailed(
            &select_callback(p2p_option, "ou_owner", "oc_real_p2p"),
            "feishu-main",
            2_000,
            Some(secret),
        )
        .unwrap()
        .unwrap();
        assert_eq!(p2p_event.source.chat_id.as_deref(), Some("oc_real_p2p"));
        assert_eq!(p2p_event.message.unwrap().text, "/effort high");

        // Group card with empty chat_id must still be rejected
        let group_empty_binding = FeishuChoiceCardBinding {
            provider_id: "feishu-main".to_string(),
            chat_id: String::new(),
            chat_type: "group".to_string(),
            user_id: "ou_owner".to_string(),
        };
        let bad_group_card = build_feishu_choice_card_with_options(
            "invalid",
            &group_empty_binding,
            &[FeishuChoiceCardOption {
                label: "High".to_string(),
                command: "/effort high".to_string(),
            }],
            1_000,
            false,
            Some(secret),
        );
        let bad_opt = bad_group_card["body"]["elements"][1]["options"][0]["value"]
            .as_str()
            .unwrap();
        assert!(normalize_feishu_card_action_detailed(
            &select_callback(bad_opt, "ou_owner", "oc_group_1"),
            "feishu-main",
            2_000,
            Some(secret),
        )
        .is_err());
    }

    #[test]
    fn quick_action_bar_builds_signed_buttons_and_filters_disallowed_commands() {
        let bar = build_feishu_quick_action_bar(
            "agent_actions",
            &binding("p2p"),
            &[
                FeishuQuickActionButton {
                    label: "⏹ 停止".to_string(),
                    command: "/stop".to_string(),
                    danger: true,
                },
                FeishuQuickActionButton {
                    label: "📊 状态".to_string(),
                    command: "/status".to_string(),
                    danger: false,
                },
                FeishuQuickActionButton {
                    label: "非法".to_string(),
                    command: "/rm -rf /".to_string(),
                    danger: false,
                },
            ],
            5_000,
            Some("sec"),
        )
        .expect("quick action bar");
        assert_eq!(bar["tag"], "column_set");
        let columns = bar["columns"].as_array().unwrap();
        assert_eq!(columns.len(), 2);
        let stop_btn = &columns[0]["elements"][0];
        assert_eq!(stop_btn["type"], "danger_text");
        let val = &stop_btn["behaviors"][0]["value"];
        assert_eq!(val["command"], "/stop");
        assert!(val["sig"].as_str().is_some_and(|s| s.len() == 32));
    }

    #[test]
    fn ws_message_dispatches_card_actions_and_rejects_invalid_clicks() {
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let sink = EventSink::from(sender);
        let raw = callback("/effort high", "group", u64::MAX);
        handle_ws_message(&raw.to_string(), "feishu-main", &sink);
        let event = events.try_recv().expect("card action event");
        assert_eq!(event.event_id, "evt_click_1");
        assert_eq!(event.source.message_id, None);
        assert_eq!(event.message.unwrap().text, "/effort high");

        let invalid = select_callback(
            &binding_value_string("/effort high", "group", u64::MAX),
            "ou_other",
            "oc_chat",
        );
        handle_ws_message(&invalid.to_string(), "feishu-main", &sink);
        assert!(events.try_recv().is_err());

        handle_ws_message("not-json", "feishu-main", &sink);
        handle_ws_message(r#"{"type":"pong"}"#, "feishu-main", &sink);
        assert!(events.try_recv().is_err());

        assert!(is_allowed_choice_command("/manager_choice wt_abc123 0"));
        assert!(is_allowed_choice_command("/manager_choice wt_abc123 19"));
        assert!(!is_allowed_choice_command("/manager_choice wt_abc123 20"));
        assert!(!is_allowed_choice_command("/manager_choice ../escape 0"));
        assert!(!is_allowed_choice_command("/manager_choice wt_1 0 extra"));
        assert!(!is_allowed_choice_command("/unknown wt_1 0"));
        assert!(is_allowed_choice_command("/task_stop wt_1234abcd"));
        assert!(!is_allowed_choice_command("/task_stop ../bad"));
    }

    #[test]
    fn permission_ws_message_persists_bot_added_lifecycle_events() {
        let temp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::im_gateway::ImEventStore::new(temp.path()));
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let sink =
            EventSink::with_durable_store(sender, std::sync::Arc::clone(&store), "feishu-main");
        let raw = serde_json::json!({
            "header": {
                "event_id": "evt-bot-added-ws",
                "event_type": "im.chat.member.bot.added_v1"
            },
            "event": {"chat_id": "oc_group"}
        });

        handle_ws_message(&raw.to_string(), "feishu-main", &sink);
        assert_eq!(
            events.try_recv().unwrap().event_type,
            crate::im_gateway::feishu_group_permission::BOT_JOINED_EVENT_TYPE
        );
        assert_eq!(store.pending_by_provider("feishu-main").len(), 1);
    }

    #[test]
    fn card_action_toasts_rejects_and_ephemeral_event_detection_cover_all_variants() {
        for (cmd, label, expected_type) in [
            ("/stop", None, "info"),
            ("/task_stop wt_1", None, "info"),
            ("/status", None, "info"),
            ("/help", None, "info"),
            ("/pwd", None, "info"),
            ("/q", None, "info"),
            ("/tasks", None, "info"),
            ("/schedules", None, "info"),
            ("/clear", None, "success"),
            ("/reset", None, "success"),
            ("/model", None, "info"),
            ("/model clear", None, "success"),
            ("/model gpt-5", None, "success"),
            ("/effort", None, "info"),
            ("/effort clear", None, "success"),
            ("/effort high", None, "success"),
            ("/resume", None, "info"),
            ("/resume new", None, "success"),
            ("/resume sess-1", None, "success"),
            ("/manager_choice wt_1 0", Some("方案 A"), "success"),
            ("/uir_answer u_1 0", None, "success"),
            ("/other", None, "info"),
        ] {
            let (ty, content) = toast_for_accepted_command(cmd, label);
            assert_eq!(ty, expected_type, "command={cmd}");
            assert!(!content.is_empty());
        }

        for reject in [
            CardActionReject::UnauthorizedOperator,
            CardActionReject::Expired,
            CardActionReject::InvalidSignature,
            CardActionReject::ContextMismatch("mismatch".into()),
            CardActionReject::UnsupportedCommand,
            CardActionReject::InvalidPayload("bad".into()),
        ] {
            let resp = reject.toast_response();
            assert!(resp["toast"]["type"].as_str().is_some());
            assert!(resp["toast"]["content"].as_str().is_some());
        }

        // Ephemeral event detection with object, string, and non-callback events
        let mut ev = ImEvent {
            event_id: "e1".into(),
            provider_id: "p1".into(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".into(),
            source: ImEventSource::default(),
            message: Some(ImEventMessage {
                raw_type: Some("interactive_callback".into()),
                raw_content: Some(serde_json::json!({"ephemeral": true})),
                ..Default::default()
            }),
            received_at: 0,
            raw_digest: None,
        };
        assert!(is_ephemeral_card_callback_event(&ev));
        ev.message.as_mut().unwrap().raw_content =
            Some(serde_json::Value::String(r#"{"ephemeral":true}"#.into()));
        assert!(is_ephemeral_card_callback_event(&ev));
        ev.message.as_mut().unwrap().raw_type = Some("text".into());
        assert!(!is_ephemeral_card_callback_event(&ev));
        ev.message = None;
        assert!(!is_ephemeral_card_callback_event(&ev));
    }
}
