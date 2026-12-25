use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::debug;

use bifrost_core::{BifrostError, Result};

use super::{current_timestamp_secs, without_root_card_header, FeishuProvider};
use crate::im_gateway::types::{ImProviderConfig, SendResult};

pub(super) const CHAT_INFO_CACHE_TTL_SECS: u64 = 600;
pub(super) const CHAT_INFO_CACHE_MAX_ENTRIES: usize = 1024;
const MAX_FOLLOW_UPS: usize = 3;
const MAX_FOLLOW_UP_CHARS: usize = 100;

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
