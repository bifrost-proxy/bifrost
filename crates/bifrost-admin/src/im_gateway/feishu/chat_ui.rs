use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::debug;

use bifrost_core::{BifrostError, Result};

use super::{
    build_post_markdown_content, current_timestamp_secs, without_root_card_header, FeishuProvider,
};
use crate::im_gateway::types::{ImProviderConfig, ImTarget, SendResult};

pub(super) const CHAT_INFO_CACHE_TTL_SECS: u64 = 600;
pub(super) const CHAT_INFO_CACHE_MAX_ENTRIES: usize = 1024;
const MAX_FOLLOW_UPS: usize = 3;
const MAX_FOLLOW_UP_CHARS: usize = 100;

/// Conservative byte budget for serialized Feishu `post` rich-text JSON
/// `content` payloads (official Feishu limit is 30 KB; 24 KiB leaves 6 KiB
/// safety headroom for Unicode/JSON escaping).
pub(crate) const FEISHU_POST_CONTENT_MAX_BYTES: usize = 24 * 1024;

/// Conservative byte budget for serialized Feishu interactive Card JSON 2.0
/// payloads (matching `progress_card.rs`'s 24 KiB standard budget).
pub(crate) const FEISHU_INTERACTIVE_CARD_MAX_BYTES: usize = 24 * 1024;

/// Safe byte cap used ONLY when both inline message send AND `.md` file upload
/// fail, ensuring the emergency degraded notice fits comfortably under Feishu
/// limits without cutting Markdown tables or code fences in half.
const FEISHU_EMERGENCY_FALLBACK_MAX_BYTES: usize = 4 * 1024;

/// Non-fatal Feishu `push_follow_up` error codes that should be silently
/// ignored so follow-up suggestions never disrupt the primary reply.
const NON_FATAL_FOLLOW_UP_CODES: &[i64] = &[230002, 230003, 230006, 230011];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatInfo {
    pub chat_id: String,
    pub name: Option<String>,
    pub chat_mode: Option<String>,
    pub group_message_type: Option<String>,
    pub external: bool,
}

impl FeishuChatInfo {
    /// Ephemeral cards (`POST /open-apis/ephemeral/v1/send`) are supported in
    /// standard groups and thread-style groups (`chat_mode == "group"`), but
    /// NOT in pure topic groups (`chat_mode == "topic"`).
    pub fn supports_ephemeral(&self) -> bool {
        !self
            .chat_mode
            .as_deref()
            .is_some_and(|mode| mode.eq_ignore_ascii_case("topic"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatTabContent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting_minute: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatTab {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_name: Option<String>,
    pub tab_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_content: Option<FeishuChatTabContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab_config: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatTopNotice {
    pub action_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuPin {
    pub message_id: String,
    #[serde(default)]
    pub chat_id: Option<String>,
    #[serde(default)]
    pub operator_id: Option<String>,
    #[serde(default)]
    pub operator_id_type: Option<String>,
    #[serde(default)]
    pub create_time: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuPinListPage {
    pub items: Vec<FeishuPin>,
    pub has_more: bool,
    pub page_token: Option<String>,
}

/// Format Feishu group UI / management API error codes with actionable guidance
/// so callers can degrade gracefully when bot admin role or external sharing
/// permissions are missing.
pub fn format_feishu_chat_ui_error(operation: &str, code: i64, msg: &str) -> BifrostError {
    match code {
        232055 | 230046 => BifrostError::Config(format!(
            "{operation}失败：请先将该飞书机器人设为群管理员后重试 (code={code}, msg={msg})"
        )),
        232033 => BifrostError::Config(format!(
            "{operation}失败：当前外部群未开启对外共享权限，已降级跳过 (code={code}, msg={msg})"
        )),
        230027 | 99991672 | 99991679 => BifrostError::Config(format!(
            "{operation}失败：应用缺少对应飞书权限 Scope，请检查飞书开发者后台权限配置 (code={code}, msg={msg})"
        )),
        _ => BifrostError::Network(format!("{operation} failed: code={code}, msg={msg}")),
    }
}

pub(super) fn parse_feishu_chat_info(
    chat_id: &str,
    value: &Value,
) -> std::result::Result<FeishuChatInfo, String> {
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if code != 0 {
        let message = value.get("msg").and_then(Value::as_str).unwrap_or_default();
        return Err(format!(
            "fetch Feishu chat information failed: code={code}, msg={message}"
        ));
    }
    let data = value
        .get("data")
        .ok_or_else(|| "fetch Feishu chat information response missing data".to_string())?;
    let opt_str = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
    };
    Ok(FeishuChatInfo {
        chat_id: opt_str("chat_id").unwrap_or_else(|| chat_id.trim().to_string()),
        name: opt_str("name"),
        chat_mode: opt_str("chat_mode"),
        group_message_type: opt_str("group_message_type"),
        external: data
            .get("external")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn check_api_code(operation: &str, value: &Value) -> Result<()> {
    let code = value
        .get("code")
        .and_then(Value::as_i64)
        .unwrap_or_default();
    if code != 0 {
        let msg = value.get("msg").and_then(Value::as_str).unwrap_or_default();
        return Err(format_feishu_chat_ui_error(operation, code, msg));
    }
    Ok(())
}

fn normalize_follow_up_items(follow_ups: &[String]) -> Vec<Value> {
    follow_ups
        .iter()
        .map(|item| item.trim())
        .filter(|item| !item.is_empty())
        .take(MAX_FOLLOW_UPS)
        .map(|item| {
            let truncated = if item.chars().count() > MAX_FOLLOW_UP_CHARS {
                item.chars().take(MAX_FOLLOW_UP_CHARS).collect::<String>()
            } else {
                item.to_string()
            };
            json!({ "content": truncated })
        })
        .collect()
}

impl FeishuProvider {
    fn chat_info_cache_key(config: &ImProviderConfig, chat_id: &str) -> (String, String) {
        let scope = format!(
            "{}|{}",
            Self::base_url(config),
            config.app_id.as_deref().unwrap_or_default()
        );
        (scope, chat_id.trim().to_string())
    }

    /// Fetch structured Feishu chat metadata (`name`, `chat_mode`,
    /// `group_message_type`, `external`) with bounded TTL caching.
    pub async fn fetch_chat_info(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
    ) -> Result<FeishuChatInfo> {
        let chat_id = chat_id.trim();
        if chat_id.is_empty() {
            return Err(BifrostError::Config("Feishu chat_id is empty".to_string()));
        }
        let now = current_timestamp_secs();
        let cache_key = Self::chat_info_cache_key(config, chat_id);
        {
            let cache = self.chat_info_cache.read();
            if let Some((info, expires_at)) = cache.get(&cache_key) {
                if now < *expires_at {
                    return Ok(info.clone());
                }
            }
        }

        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let url = format!(
            "{base_url}/im/v1/chats/{}?user_id_type=open_id",
            urlencoding::encode(chat_id)
        );
        let response = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!(
                    "fetch Feishu chat information request failed: {error}"
                ))
            })?;
        let value: Value = response.json().await.map_err(|error| {
            BifrostError::Network(format!(
                "fetch Feishu chat information response parse failed: {error}"
            ))
        })?;
        let info = parse_feishu_chat_info(chat_id, &value).map_err(BifrostError::Network)?;

        {
            let mut cache = self.chat_info_cache.write();
            if cache.len() >= CHAT_INFO_CACHE_MAX_ENTRIES {
                cache.retain(|_, (_, exp)| *exp > now);
                if cache.len() >= CHAT_INFO_CACHE_MAX_ENTRIES {
                    if let Some(first_key) = cache.keys().next().cloned() {
                        cache.remove(&first_key);
                    }
                }
            }
            cache.insert(
                cache_key,
                (info.clone(), now.saturating_add(CHAT_INFO_CACHE_TTL_SECS)),
            );
        }

        Ok(info)
    }

    /// Check whether `open_id` is a member of `chat_id` via
    /// `GET /open-apis/im/v1/chats/:chat_id/members?member_id_type=open_id`
    /// with bounded TTL caching (300s).
    pub async fn is_user_in_chat(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        open_id: &str,
    ) -> Result<bool> {
        const MEMBER_CACHE_TTL_SECS: u64 = 300;
        const MEMBER_CACHE_MAX_ENTRIES: usize = 2048;
        const MAX_MEMBER_PAGES: usize = 10;

        let chat_id = chat_id.trim();
        let open_id = open_id.trim();
        if chat_id.is_empty() || open_id.is_empty() {
            return Err(BifrostError::Config(
                "is_user_in_chat requires non-empty chat_id and open_id".to_string(),
            ));
        }

        let now = current_timestamp_secs();
        let scope = format!(
            "{}|{}",
            Self::base_url(config),
            config.app_id.as_deref().unwrap_or_default()
        );
        let cache_key = (scope, chat_id.to_string(), open_id.to_string());
        {
            let cache = self.chat_member_cache.read();
            if let Some((present, expires_at)) = cache.get(&cache_key) {
                if now < *expires_at {
                    return Ok(*present);
                }
            }
        }

        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let mut page_token: Option<String> = None;
        let mut found = false;

        for _ in 0..MAX_MEMBER_PAGES {
            let mut url = format!(
                "{base_url}/im/v1/chats/{}/members?member_id_type=open_id&page_size=100",
                urlencoding::encode(chat_id)
            );
            if let Some(ref pt) = page_token {
                url.push_str(&format!("&page_token={}", urlencoding::encode(pt)));
            }
            let resp = self
                .http
                .get(&url)
                .header("Authorization", format!("Bearer {token}"))
                .send()
                .await
                .map_err(|error| {
                    BifrostError::Network(format!(
                        "feishu list_chat_members request failed: {error}"
                    ))
                })?;
            let body: Value = resp.json().await.map_err(|error| {
                BifrostError::Network(format!(
                    "feishu list_chat_members response parse failed: {error}"
                ))
            })?;
            check_api_code("list_chat_members", &body)?;
            if let Some(items) = body.pointer("/data/items").and_then(Value::as_array) {
                if items.iter().any(|item| {
                    item.get("member_id").and_then(Value::as_str).map(str::trim) == Some(open_id)
                }) {
                    found = true;
                    break;
                }
            }
            let has_more = body
                .pointer("/data/has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let next_token = body
                .pointer("/data/page_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string);
            if !has_more || next_token.is_none() {
                break;
            }
            page_token = next_token;
        }

        {
            let mut cache = self.chat_member_cache.write();
            if cache.len() >= MEMBER_CACHE_MAX_ENTRIES {
                cache.retain(|_, (_, exp)| *exp > now);
                if cache.len() >= MEMBER_CACHE_MAX_ENTRIES {
                    if let Some(first_key) = cache.keys().next().cloned() {
                        cache.remove(&first_key);
                    }
                }
            }
            cache.insert(
                cache_key,
                (found, now.saturating_add(MEMBER_CACHE_TTL_SECS)),
            );
        }

        Ok(found)
    }

    /// Push 1..=3 clickable P2P follow-up suggestion bubbles onto a bot-sent
    /// message (`POST /open-apis/im/v1/messages/:message_id/push_follow_up`).
    ///
    /// Non-fatal Feishu error codes (`230002`, `230003`, `230006`, `230011`)
    /// are logged at `debug` and treated as `Ok(())` so follow-up bubbles never
    /// disrupt the primary reply.
    pub async fn push_follow_up(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
        follow_ups: &[String],
    ) -> Result<()> {
        let message_id = message_id.trim();
        if message_id.is_empty() {
            return Ok(());
        }
        let items = normalize_follow_up_items(follow_ups);
        if items.is_empty() {
            return Ok(());
        }

        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let url = format!(
            "{base_url}/im/v1/messages/{}/push_follow_up",
            urlencoding::encode(message_id)
        );
        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({ "follow_ups": items }))
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!("feishu push_follow_up request failed: {error}"))
            })?;
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!(
                "feishu push_follow_up response parse failed: {error}"
            ))
        })?;
        let code = body.get("code").and_then(Value::as_i64).unwrap_or_default();
        if code == 0 {
            return Ok(());
        }
        let msg = body.get("msg").and_then(Value::as_str).unwrap_or_default();
        if NON_FATAL_FOLLOW_UP_CODES.contains(&code) {
            debug!(
                message_id,
                code, msg, "ignoring non-fatal Feishu push_follow_up error"
            );
            return Ok(());
        }
        Err(BifrostError::Network(format!(
            "feishu push_follow_up failed: code={code}, msg={msg}"
        )))
    }

    /// Send an ephemeral interactive card visible only to `open_id` in `chat_id`
    /// (`POST /open-apis/ephemeral/v1/send`).
    pub async fn send_ephemeral_card(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        open_id: &str,
        card: Value,
    ) -> Result<SendResult> {
        let chat_id = chat_id.trim();
        let open_id = open_id.trim();
        if chat_id.is_empty() || open_id.is_empty() {
            return Err(BifrostError::Config(
                "send_ephemeral_card requires non-empty chat_id and open_id".to_string(),
            ));
        }
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let url = format!("{base_url}/ephemeral/v1/send");
        let card = without_root_card_header(card);
        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "chat_id": chat_id,
                "open_id": open_id,
                "msg_type": "interactive",
                "card": card,
            }))
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!(
                    "feishu send_ephemeral_card request failed: {error}"
                ))
            })?;
        let request_id = resp
            .headers()
            .get("x-tt-logid")
            .and_then(|value| value.to_str().ok())
            .map(ToString::to_string);
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!(
                "feishu send_ephemeral_card response parse failed: {error}"
            ))
        })?;
        check_api_code("send_ephemeral_card", &body)?;
        let message_id = body
            .pointer("/data/message_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
        Ok(SendResult {
            message_id,
            request_id,
            thread_id: None,
        })
    }

    /// Delete a previously sent ephemeral card (`POST /open-apis/ephemeral/v1/delete`).
    pub async fn delete_ephemeral_card(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
    ) -> Result<()> {
        let message_id = message_id.trim();
        if message_id.is_empty() {
            return Ok(());
        }
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let url = format!("{base_url}/ephemeral/v1/delete");
        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({ "message_id": message_id }))
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!(
                    "feishu delete_ephemeral_card request failed: {error}"
                ))
            })?;
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!(
                "feishu delete_ephemeral_card response parse failed: {error}"
            ))
        })?;
        check_api_code("delete_ephemeral_card", &body)
    }

    // -----------------------------------------------------------------------
    // Group UI Management OpenAPIs: chat_tabs / top_notice / pins / menu_tree
    // -----------------------------------------------------------------------

    pub async fn list_chat_tabs(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
    ) -> Result<Vec<FeishuChatTab>> {
        let url = format!(
            "{}/im/v1/chats/{}/chat_tabs/list_tabs",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let body = self
            .send_chat_ui_json(config, reqwest::Method::GET, &url, None, "list_chat_tabs")
            .await?;
        parse_chat_tabs(&body)
    }

    pub async fn create_chat_tabs(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        tabs: &[FeishuChatTab],
    ) -> Result<Vec<FeishuChatTab>> {
        let url = format!(
            "{}/im/v1/chats/{}/chat_tabs",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "chat_tabs": tabs });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::POST,
                &url,
                Some(&payload),
                "create_chat_tabs",
            )
            .await?;
        parse_chat_tabs(&body)
    }

    pub async fn update_chat_tabs(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        tabs: &[FeishuChatTab],
    ) -> Result<Vec<FeishuChatTab>> {
        let url = format!(
            "{}/im/v1/chats/{}/chat_tabs/update_tabs",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "chat_tabs": tabs });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::POST,
                &url,
                Some(&payload),
                "update_chat_tabs",
            )
            .await?;
        parse_chat_tabs(&body)
    }

    pub async fn delete_chat_tabs(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        tab_ids: &[String],
    ) -> Result<Vec<FeishuChatTab>> {
        let url = format!(
            "{}/im/v1/chats/{}/chat_tabs/delete_tabs",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "tab_ids": tab_ids });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::DELETE,
                &url,
                Some(&payload),
                "delete_chat_tabs",
            )
            .await?;
        parse_chat_tabs(&body)
    }

    pub async fn sort_chat_tabs(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        tab_ids: &[String],
    ) -> Result<Vec<FeishuChatTab>> {
        let url = format!(
            "{}/im/v1/chats/{}/chat_tabs/sort_tabs",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "tab_ids": tab_ids });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::POST,
                &url,
                Some(&payload),
                "sort_chat_tabs",
            )
            .await?;
        parse_chat_tabs(&body)
    }

    pub async fn put_top_notice(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        notices: &[FeishuChatTopNotice],
    ) -> Result<()> {
        let url = format!(
            "{}/im/v1/chats/{}/top_notice/put_top_notice",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "chat_top_notice": notices });
        self.send_chat_ui_json(
            config,
            reqwest::Method::POST,
            &url,
            Some(&payload),
            "put_top_notice",
        )
        .await?;
        Ok(())
    }

    pub async fn delete_top_notice(&self, config: &ImProviderConfig, chat_id: &str) -> Result<()> {
        let url = format!(
            "{}/im/v1/chats/{}/top_notice/delete_top_notice",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({});
        self.send_chat_ui_json(
            config,
            reqwest::Method::POST,
            &url,
            Some(&payload),
            "delete_top_notice",
        )
        .await?;
        Ok(())
    }

    pub async fn create_pin(
        &self,
        config: &ImProviderConfig,
        message_id: &str,
    ) -> Result<FeishuPin> {
        let message_id = message_id.trim();
        let url = format!("{}/im/v1/pins", Self::base_url(config));
        let payload = json!({ "message_id": message_id });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::POST,
                &url,
                Some(&payload),
                "create_pin",
            )
            .await?;
        let pin = body
            .pointer("/data/pin")
            .cloned()
            .unwrap_or_else(|| json!({ "message_id": message_id }));
        serde_json::from_value(pin).map_err(|error| {
            BifrostError::Network(format!("feishu create_pin response decode failed: {error}"))
        })
    }

    pub async fn delete_pin(&self, config: &ImProviderConfig, message_id: &str) -> Result<()> {
        let url = format!(
            "{}/im/v1/pins/{}",
            Self::base_url(config),
            urlencoding::encode(message_id.trim())
        );
        self.send_chat_ui_json(config, reqwest::Method::DELETE, &url, None, "delete_pin")
            .await?;
        Ok(())
    }

    pub async fn list_pins(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        start_time: Option<&str>,
        end_time: Option<&str>,
        page_size: Option<usize>,
        page_token: Option<&str>,
    ) -> Result<FeishuPinListPage> {
        let mut query = vec![format!("chat_id={}", urlencoding::encode(chat_id.trim()))];
        if let Some(v) = start_time.map(str::trim).filter(|v| !v.is_empty()) {
            query.push(format!("start_time={}", urlencoding::encode(v)));
        }
        if let Some(v) = end_time.map(str::trim).filter(|v| !v.is_empty()) {
            query.push(format!("end_time={}", urlencoding::encode(v)));
        }
        if let Some(size) = page_size {
            query.push(format!("page_size={}", size.clamp(1, 50)));
        }
        if let Some(v) = page_token.map(str::trim).filter(|v| !v.is_empty()) {
            query.push(format!("page_token={}", urlencoding::encode(v)));
        }
        let url = format!("{}/im/v1/pins?{}", Self::base_url(config), query.join("&"));
        let body = self
            .send_chat_ui_json(config, reqwest::Method::GET, &url, None, "list_pins")
            .await?;
        let items: Vec<FeishuPin> = body
            .pointer("/data/items")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| {
                BifrostError::Network(format!("feishu list_pins items decode failed: {error}"))
            })?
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
        Ok(FeishuPinListPage {
            items,
            has_more,
            page_token,
        })
    }

    pub async fn get_chat_menu_tree(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
    ) -> Result<Value> {
        let url = format!(
            "{}/im/v1/chats/{}/menu_tree",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::GET,
                &url,
                None,
                "get_chat_menu_tree",
            )
            .await?;
        Ok(body
            .pointer("/data/menu_tree")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub async fn create_chat_menu_tree(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        menu_tree: &Value,
    ) -> Result<Value> {
        let url = format!(
            "{}/im/v1/chats/{}/menu_tree",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "menu_tree": menu_tree });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::POST,
                &url,
                Some(&payload),
                "create_chat_menu_tree",
            )
            .await?;
        Ok(body
            .pointer("/data/menu_tree")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub async fn delete_chat_menu_tree(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        chat_menu_top_level_ids: &[String],
    ) -> Result<Value> {
        let url = format!(
            "{}/im/v1/chats/{}/menu_tree",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "chat_menu_top_level_ids": chat_menu_top_level_ids });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::DELETE,
                &url,
                Some(&payload),
                "delete_chat_menu_tree",
            )
            .await?;
        Ok(body
            .pointer("/data/menu_tree")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub async fn sort_chat_menu_tree(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        chat_menu_top_level_ids: &[String],
    ) -> Result<Value> {
        let url = format!(
            "{}/im/v1/chats/{}/menu_tree/sort",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim())
        );
        let payload = json!({ "chat_menu_top_level_ids": chat_menu_top_level_ids });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::POST,
                &url,
                Some(&payload),
                "sort_chat_menu_tree",
            )
            .await?;
        Ok(body
            .pointer("/data/menu_tree")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub async fn patch_chat_menu_item(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        menu_item_id: &str,
        update_fields: &[String],
        chat_menu_item: &Value,
    ) -> Result<Value> {
        let url = format!(
            "{}/im/v1/chats/{}/menu_items/{}",
            Self::base_url(config),
            urlencoding::encode(chat_id.trim()),
            urlencoding::encode(menu_item_id.trim())
        );
        let payload = json!({
            "update_fields": update_fields,
            "chat_menu_item": chat_menu_item,
        });
        let body = self
            .send_chat_ui_json(
                config,
                reqwest::Method::PATCH,
                &url,
                Some(&payload),
                "patch_chat_menu_item",
            )
            .await?;
        Ok(body
            .pointer("/data/chat_menu_item")
            .cloned()
            .unwrap_or(Value::Null))
    }

    async fn send_chat_ui_json(
        &self,
        config: &ImProviderConfig,
        method: reqwest::Method,
        url: &str,
        payload: Option<&Value>,
        operation: &str,
    ) -> Result<Value> {
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let mut req = self
            .http
            .request(method, url)
            .header("Authorization", format!("Bearer {token}"));
        if let Some(body) = payload {
            req = req.json(body);
        }
        let resp = req.send().await.map_err(|error| {
            BifrostError::Network(format!("feishu {operation} request failed: {error}"))
        })?;
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!("feishu {operation} response parse failed: {error}"))
        })?;
        check_api_code(operation, &body)?;
        Ok(body)
    }
}

fn parse_chat_tabs(body: &Value) -> Result<Vec<FeishuChatTab>> {
    body.pointer("/data/chat_tabs")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| {
            BifrostError::Network(format!("feishu chat_tabs response decode failed: {error}"))
        })
        .map(Option::unwrap_or_default)
}

// ---------------------------------------------------------------------------
// Feishu Message Overflow -> `.md` File Attachment Delivery
// ---------------------------------------------------------------------------

pub(crate) fn feishu_post_markdown_exceeds_limit(markdown: &str) -> bool {
    build_post_markdown_content(markdown).to_string().len() > FEISHU_POST_CONTENT_MAX_BYTES
}

pub(crate) fn feishu_card_exceeds_limit(card: &Value) -> bool {
    serde_json::to_vec(card)
        .map(|bytes| bytes.len() > FEISHU_INTERACTIVE_CARD_MAX_BYTES)
        .unwrap_or(true)
}

/// Detect Feishu OpenAPI errors caused by message/card payload size overflow so
/// senders can transparently retry by uploading the full Markdown as a `.md`
/// document attachment.
pub(crate) fn is_feishu_message_oversize_error(error: &BifrostError) -> bool {
    let message = error.to_string();
    let lower = message.to_ascii_lowercase();
    if message.contains("code=230025") || message.contains("code=200860") {
        return true;
    }
    let mentions_size = lower.contains("content length exceeds")
        || lower.contains("exceeds the limit")
        || lower.contains("exceeds max")
        || lower.contains("message size")
        || lower.contains("too large")
        || lower.contains("too long")
        || message.contains("超限")
        || message.contains("过大")
        || message.contains("超出限制");
    mentions_size && (message.contains("feishu") || message.contains("code=2300"))
}

/// Build a syntax-safe emergency degraded Markdown preview when BOTH inline
/// delivery and `.md` file upload fail. Never cuts a Markdown table row or
/// fenced code block in half.
pub(crate) fn build_safe_markdown_fallback_notice(
    full_markdown: &str,
    file_name: &str,
    upload_error: &str,
) -> String {
    let footer = format!(
        "\n\n⚠️ 完整内容超过飞书单条消息上限，且自动上传 Markdown 文档 `{file_name}` 失败（{}），已安全省略后续内容以避免破坏格式。",
        upload_error.trim()
    );
    let mut kept_lines: Vec<&str> = Vec::new();
    let mut used_bytes = 0usize;
    let mut in_code_fence = false;
    let mut table_start_idx: Option<usize> = None;
    let mut truncated = false;

    for line in full_markdown.lines() {
        let trimmed = line.trim_start();
        let line_bytes = line.len() + 1;
        if used_bytes.saturating_add(line_bytes) > FEISHU_EMERGENCY_FALLBACK_MAX_BYTES {
            truncated = true;
            // Never emit a half-sliced Markdown table: rewind to before the
            // table block if we ran out of space mid-table.
            if let Some(start) = table_start_idx {
                kept_lines.truncate(start);
            }
            break;
        }
        if trimmed.starts_with("```") {
            in_code_fence = !in_code_fence;
            table_start_idx = None;
        } else if !in_code_fence && trimmed.starts_with('|') {
            if table_start_idx.is_none() {
                table_start_idx = Some(kept_lines.len());
            }
        } else if !in_code_fence {
            table_start_idx = None;
        }
        kept_lines.push(line);
        used_bytes = used_bytes.saturating_add(line_bytes);
    }

    let mut body = kept_lines.join("\n").trim_end().to_string();
    if truncated && in_code_fence {
        body.push_str("\n```");
    }
    if body.is_empty() {
        footer.trim_start().to_string()
    } else {
        format!("{body}{footer}")
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FeishuMarkdownOverflowOptions<'a> {
    pub file_name: &'a str,
    pub guide_message: &'a str,
    pub reply_to_message_id: Option<&'a str>,
    pub reply_in_thread: bool,
    pub fallback_reply_to_root_id: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub(crate) enum FeishuMarkdownDelivery {
    Inline(SendResult),
    MarkdownFile {
        file_result: SendResult,
        notice_result: Option<SendResult>,
    },
    EmergencyFallback(SendResult),
}

impl FeishuMarkdownDelivery {
    pub(crate) fn primary_message_id(&self) -> Option<&str> {
        match self {
            Self::Inline(res) | Self::EmergencyFallback(res) => res.message_id.as_deref(),
            Self::MarkdownFile {
                file_result,
                notice_result,
            } => notice_result
                .as_ref()
                .and_then(|res| res.message_id.as_deref())
                .or(file_result.message_id.as_deref()),
        }
    }

    pub(crate) fn primary_thread_id(&self) -> Option<&str> {
        match self {
            Self::Inline(res) | Self::EmergencyFallback(res) => res.thread_id.as_deref(),
            Self::MarkdownFile {
                file_result,
                notice_result,
            } => notice_result
                .as_ref()
                .and_then(|res| res.thread_id.as_deref())
                .or(file_result.thread_id.as_deref()),
        }
    }

    pub(crate) fn delivered_as_file(&self) -> bool {
        matches!(self, Self::MarkdownFile { .. })
    }
}

impl FeishuProvider {
    /// Mailbox retries keep the same UUID and destination. A failed thread
    /// reply must never fall through to a direct group send, including files.
    pub(crate) async fn send_mailbox_markdown(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        text: &str,
        root: Option<&str>,
        file_name: &str,
        uuid: &str,
    ) -> Result<FeishuMarkdownDelivery> {
        if !feishu_post_markdown_exceeds_limit(text) {
            let result = match root {
                Some(id) => {
                    self.reply_post_markdown(config, id, text, true, Some(uuid))
                        .await
                }
                None => {
                    self.send_post_markdown(config, target, text, Some(uuid))
                        .await
                }
            };
            match result {
                Ok(sent) => return Ok(FeishuMarkdownDelivery::Inline(sent)),
                Err(err) if is_feishu_message_oversize_error(&err) => {}
                Err(err) => return Err(err),
            }
        }
        let file_key = self
            .upload_file(
                config,
                file_name,
                text.as_bytes().to_vec(),
                Some("text/markdown; charset=utf-8"),
            )
            .await?;
        let file_result = match root {
            Some(id) => {
                self.reply_file(config, id, &file_key, true, Some(uuid))
                    .await?
            }
            None => {
                self.send_file(config, target, &file_key, Some(uuid))
                    .await?
            }
        };
        Ok(FeishuMarkdownDelivery::MarkdownFile {
            file_result,
            notice_result: None,
        })
    }

    async fn send_post_markdown_with_routing(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        markdown: &str,
        reply_to_message_id: Option<&str>,
        reply_in_thread: bool,
        fallback_reply_to_root_id: Option<&str>,
    ) -> Result<SendResult> {
        let uuid = uuid::Uuid::new_v4().to_string();
        let reply_msg_id = reply_to_message_id.map(str::trim).filter(|v| !v.is_empty());
        if let Some(msg_id) = reply_msg_id {
            match self
                .reply_post_markdown(config, msg_id, markdown, reply_in_thread, Some(&uuid))
                .await
            {
                Ok(res) => Ok(res),
                Err(primary_err) if is_feishu_message_oversize_error(&primary_err) => {
                    Err(primary_err)
                }
                Err(primary_err) => {
                    if let Some(root_id) = fallback_reply_to_root_id
                        .map(str::trim)
                        .filter(|v| !v.is_empty() && *v != msg_id)
                    {
                        let retry_uuid = uuid::Uuid::new_v4().to_string();
                        self.reply_post_markdown(
                            config,
                            root_id,
                            markdown,
                            reply_in_thread,
                            Some(&retry_uuid),
                        )
                        .await
                    } else if reply_in_thread {
                        let fallback_uuid = uuid::Uuid::new_v4().to_string();
                        self.send_post_markdown(config, target, markdown, Some(&fallback_uuid))
                            .await
                    } else {
                        Err(primary_err)
                    }
                }
            }
        } else {
            self.send_post_markdown(config, target, markdown, Some(&uuid))
                .await
        }
    }

    /// Upload `full_markdown` as a `.md` file attachment and deliver it to the
    /// target chat/thread, followed by a concise syntactically clean guide
    /// message. If uploading or sending the `.md` file fails, gracefully falls
    /// back to a syntax-safe truncated notice without splitting Markdown tables.
    pub(crate) async fn send_markdown_as_file_attachment(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        full_markdown: &str,
        opts: FeishuMarkdownOverflowOptions<'_>,
    ) -> Result<FeishuMarkdownDelivery> {
        let upload_and_send = async {
            let file_key = self
                .upload_file(
                    config,
                    opts.file_name,
                    full_markdown.as_bytes().to_vec(),
                    Some("text/markdown; charset=utf-8"),
                )
                .await?;
            let uuid = uuid::Uuid::new_v4().to_string();
            let reply_msg_id = opts
                .reply_to_message_id
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let file_result = if let Some(msg_id) = reply_msg_id {
                match self
                    .reply_file(config, msg_id, &file_key, opts.reply_in_thread, Some(&uuid))
                    .await
                {
                    Ok(res) => res,
                    Err(_) => {
                        if let Some(root_id) = opts
                            .fallback_reply_to_root_id
                            .map(str::trim)
                            .filter(|v| !v.is_empty() && *v != msg_id)
                        {
                            let retry_uuid = uuid::Uuid::new_v4().to_string();
                            match self
                                .reply_file(
                                    config,
                                    root_id,
                                    &file_key,
                                    opts.reply_in_thread,
                                    Some(&retry_uuid),
                                )
                                .await
                            {
                                Ok(res) => res,
                                Err(_) => {
                                    let direct_uuid = uuid::Uuid::new_v4().to_string();
                                    self.send_file(config, target, &file_key, Some(&direct_uuid))
                                        .await?
                                }
                            }
                        } else {
                            let direct_uuid = uuid::Uuid::new_v4().to_string();
                            self.send_file(config, target, &file_key, Some(&direct_uuid))
                                .await?
                        }
                    }
                }
            } else {
                self.send_file(config, target, &file_key, Some(&uuid))
                    .await?
            };
            Ok::<SendResult, BifrostError>(file_result)
        }
        .await;

        match upload_and_send {
            Ok(file_result) => {
                let notice_result = self
                    .send_post_markdown_with_routing(
                        config,
                        target,
                        opts.guide_message,
                        opts.reply_to_message_id,
                        opts.reply_in_thread,
                        opts.fallback_reply_to_root_id,
                    )
                    .await
                    .ok();
                Ok(FeishuMarkdownDelivery::MarkdownFile {
                    file_result,
                    notice_result,
                })
            }
            Err(upload_err) => {
                tracing::warn!(
                    provider_id = %config.id,
                    file_name = opts.file_name,
                    error = %upload_err,
                    "Feishu .md overflow attachment upload/send failed; sending syntax-safe degraded summary"
                );
                let safe_notice = build_safe_markdown_fallback_notice(
                    full_markdown,
                    opts.file_name,
                    &upload_err.to_string(),
                );
                let res = self
                    .send_post_markdown_with_routing(
                        config,
                        target,
                        &safe_notice,
                        opts.reply_to_message_id,
                        opts.reply_in_thread,
                        opts.fallback_reply_to_root_id,
                    )
                    .await?;
                Ok(FeishuMarkdownDelivery::EmergencyFallback(res))
            }
        }
    }

    /// Send Markdown via Feishu `post` rich-text when within Feishu's single
    /// message byte budget; automatically switch to uploading a `.md` document
    /// attachment + concise guide bubble if the serialized payload exceeds
    /// [`FEISHU_POST_CONTENT_MAX_BYTES`] OR if Feishu rejects the inline post
    /// with an oversize error code at runtime.
    pub(crate) async fn send_post_markdown_or_file(
        &self,
        config: &ImProviderConfig,
        target: &ImTarget,
        markdown: &str,
        opts: FeishuMarkdownOverflowOptions<'_>,
    ) -> Result<FeishuMarkdownDelivery> {
        if feishu_post_markdown_exceeds_limit(markdown) {
            return self
                .send_markdown_as_file_attachment(config, target, markdown, opts)
                .await;
        }
        match self
            .send_post_markdown_with_routing(
                config,
                target,
                markdown,
                opts.reply_to_message_id,
                opts.reply_in_thread,
                opts.fallback_reply_to_root_id,
            )
            .await
        {
            Ok(res) => Ok(FeishuMarkdownDelivery::Inline(res)),
            Err(err) if is_feishu_message_oversize_error(&err) => {
                tracing::warn!(
                    provider_id = %config.id,
                    file_name = opts.file_name,
                    error = %err,
                    "Feishu rejected inline post as oversized; retrying as .md file attachment"
                );
                self.send_markdown_as_file_attachment(config, target, markdown, opts)
                    .await
            }
            Err(err) => Err(err),
        }
    }
}
