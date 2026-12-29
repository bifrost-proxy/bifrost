use serde::{Deserialize, Serialize};
use serde_json::Value;

use bifrost_core::{BifrostError, Result};

use super::chat_ui::format_feishu_chat_ui_error;
use super::FeishuProvider;
use crate::im_gateway::types::ImProviderConfig;

pub const DEFAULT_CHAT_LIST_PAGE_SIZE: usize = 50;
pub const MAX_CHAT_LIST_PAGE_SIZE: usize = 100;
pub const DEFAULT_CHAT_MEMBERS_LIMIT: usize = 100;
pub const MAX_CHAT_MEMBERS_LIMIT: usize = 500;
const CHAT_MEMBERS_PAGE_SIZE: usize = 100;
const MAX_CHAT_MEMBER_PAGES: usize = 10;
pub const REQUIRED_CHAT_CREATE_SCOPES: &[&str] = &["im:chat:create", "im:chat"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatSummary {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_status: Option<String>,
    #[serde(default)]
    pub external: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatListPage {
    pub items: Vec<FeishuChatSummary>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatMember {
    pub member_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_key: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuChatMemberListPage {
    pub chat_id: String,
    pub items: Vec<FeishuChatMember>,
    pub member_total: Option<u64>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains_open_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_member: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuScopeItem {
    pub scope_name: String,
    pub grant_status: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_type: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeishuApplicationScopes {
    pub granted: Vec<FeishuScopeItem>,
    pub ungranted: Vec<FeishuScopeItem>,
}

impl FeishuApplicationScopes {
    /// Returns true when the app holds `im:chat:create` or `im:chat` needed
    /// for creating private collaboration groups.
    pub fn has_chat_create_scope(&self) -> bool {
        self.granted
            .iter()
            .any(|item| REQUIRED_CHAT_CREATE_SCOPES.contains(&item.scope_name.as_str()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeishuCreateChatRequest {
    pub name: String,
    pub description: Option<String>,
    pub owner_id: Option<String>,
    pub user_id_list: Vec<String>,
    pub chat_mode: String,
    pub chat_type: String,
    pub group_message_type: Option<String>,
    pub set_bot_manager: bool,
    pub uuid: Option<String>,
}

impl FeishuCreateChatRequest {
    pub fn private_group(
        name: impl Into<String>,
        owner_open_id: impl Into<String>,
        user_id_list: Vec<String>,
        uuid: Option<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: None,
            owner_id: Some(owner_open_id.into()),
            user_id_list,
            chat_mode: "group".to_string(),
            chat_type: "private".to_string(),
            group_message_type: None,
            set_bot_manager: true,
            uuid,
        }
    }
}

fn check_feishu_code(operation: &str, body: &Value) -> Result<()> {
    let code = body.get("code").and_then(Value::as_i64).unwrap_or_default();
    if code != 0 {
        let msg = body.get("msg").and_then(Value::as_str).unwrap_or_default();
        return Err(format_feishu_chat_ui_error(operation, code, msg));
    }
    Ok(())
}

impl FeishuProvider {
    /// Remove a cached `FeishuChatInfo` entry (for example when `im.chat.updated_v1` arrives).
    pub fn invalidate_chat_info_cache(&self, config: &ImProviderConfig, chat_id: &str) {
        let scope = format!(
            "{}|{}",
            Self::base_url(config),
            config.app_id.as_deref().unwrap_or_default()
        );
        self.chat_info_cache
            .write()
            .remove(&(scope, chat_id.trim().to_string()));
    }

    /// List chats the bot is currently in via `GET /open-apis/im/v1/chats`.
    pub async fn list_chats(
        &self,
        config: &ImProviderConfig,
        page_size: Option<usize>,
        page_token: Option<&str>,
    ) -> Result<FeishuChatListPage> {
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let size = page_size
            .unwrap_or(DEFAULT_CHAT_LIST_PAGE_SIZE)
            .clamp(1, MAX_CHAT_LIST_PAGE_SIZE)
            .to_string();
        let mut request = self
            .http
            .get(format!("{base_url}/im/v1/chats"))
            .header("Authorization", format!("Bearer {token}"))
            .query(&[("user_id_type", "open_id"), ("page_size", size.as_str())]);
        if let Some(pt) = page_token.map(str::trim).filter(|s| !s.is_empty()) {
            request = request.query(&[("page_token", pt)]);
        }
        let resp = request.send().await.map_err(|error| {
            BifrostError::Network(format!("feishu list_chats request failed: {error}"))
        })?;
        let body: Value = resp.json().await.map_err(|error| {
            BifrostError::Network(format!("feishu list_chats response parse failed: {error}"))
        })?;
        check_feishu_code("list_chats", &body)?;
        let items = body
            .pointer("/data/items")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(parse_chat_summary).collect())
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
        Ok(FeishuChatListPage {
            items,
            has_more,
            page_token,
        })
    }

    /// List chat members via `GET /open-apis/im/v1/chats/:chat_id/members` with
    /// optional membership check (`contains_open_id`).
    pub async fn list_chat_members(
        &self,
        config: &ImProviderConfig,
        chat_id: &str,
        limit: Option<usize>,
        page_token: Option<&str>,
        contains_open_id: Option<&str>,
    ) -> Result<FeishuChatMemberListPage> {
        let chat_id = chat_id.trim();
        if chat_id.is_empty() {
            return Err(BifrostError::Config("Feishu chat_id is empty".to_string()));
        }
        let requested_limit = limit.unwrap_or(DEFAULT_CHAT_MEMBERS_LIMIT);
        if requested_limit == 0 || requested_limit > MAX_CHAT_MEMBERS_LIMIT {
            return Err(BifrostError::Config(format!(
                "limit must be between 1 and {MAX_CHAT_MEMBERS_LIMIT}, got {requested_limit}"
            )));
        }
        let contains = contains_open_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;

        let mut members = Vec::new();
        let mut next_token = page_token
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let mut has_more = false;
        let mut member_total: Option<u64> = None;

        for _ in 0..MAX_CHAT_MEMBER_PAGES {
            let remaining = requested_limit.saturating_sub(members.len());
            if remaining == 0 {
                break;
            }
            let page_size = remaining.min(CHAT_MEMBERS_PAGE_SIZE);
            let mut url = format!(
                "{base_url}/im/v1/chats/{}/members?member_id_type=open_id&page_size={page_size}",
                urlencoding::encode(chat_id)
            );
            if let Some(ref pt) = next_token {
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
            check_feishu_code("list_chat_members", &body)?;
            if member_total.is_none() {
                member_total = body.pointer("/data/member_total").and_then(Value::as_u64);
            }
            if let Some(items) = body.pointer("/data/items").and_then(Value::as_array) {
                for item in items {
                    if members.len() >= requested_limit {
                        break;
                    }
                    if let Some(parsed) = parse_chat_member(item) {
                        members.push(parsed);
                    }
                }
            }
            has_more = body
                .pointer("/data/has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            next_token = body
                .pointer("/data/page_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string);
            if !has_more || next_token.is_none() || members.len() >= requested_limit {
                break;
            }
        }

        let is_member = if let Some(ref target_open_id) = contains {
            if members.iter().any(|m| m.member_id == *target_open_id) {
                Some(true)
            } else if has_more {
                Some(
                    self.is_user_in_chat(config, chat_id, target_open_id)
                        .await?,
                )
            } else {
                Some(false)
            }
        } else {
            None
        };

        Ok(FeishuChatMemberListPage {
            chat_id: chat_id.to_string(),
            items: members,
            member_total,
            has_more,
            page_token: next_token,
            contains_open_id: contains,
            is_member,
        })
    }

    /// List all application scopes and partition them into granted vs ungranted
    /// via `GET /open-apis/application/v6/scopes`.
    pub async fn list_application_scopes(
        &self,
        config: &ImProviderConfig,
    ) -> Result<FeishuApplicationScopes> {
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let mut page_token: Option<String> = None;
        let mut granted = Vec::new();
        let mut ungranted = Vec::new();

        for _ in 0..20 {
            let mut request = self
                .http
                .get(format!("{base_url}/application/v6/scopes"))
                .header("Authorization", format!("Bearer {token}"))
                .query(&[("page_size", "100")]);
            if let Some(pt) = page_token.as_deref() {
                request = request.query(&[("page_token", pt)]);
            }
            let response = request.send().await.map_err(|error| {
                BifrostError::Network(format!("query Feishu application scopes failed: {error}"))
            })?;
            let status = response.status();
            let value: Value = response.json().await.map_err(|error| {
                BifrostError::Network(format!(
                    "parse Feishu application scopes response failed: {error}"
                ))
            })?;
            if !status.is_success() {
                return Err(BifrostError::Network(format!(
                    "query Feishu application scopes failed: status={status}"
                )));
            }
            let code = value
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            if code != 0 {
                let message = value.get("msg").and_then(Value::as_str).unwrap_or_default();
                return Err(BifrostError::Network(format!(
                    "query Feishu application scopes failed: code={code}, msg={message}"
                )));
            }
            let data = value.get("data").ok_or_else(|| {
                BifrostError::Network("Feishu application scopes response missing data".to_string())
            })?;
            let scopes = data
                .get("scopes")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    BifrostError::Network(
                        "Feishu application scopes response missing data.scopes".to_string(),
                    )
                })?;
            for item in scopes {
                let Some(scope_name) = item
                    .get("scope_name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let grant_status = item
                    .get("grant_status")
                    .and_then(Value::as_i64)
                    .unwrap_or_default();
                let scope_type = item
                    .get("scope_type")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let parsed = FeishuScopeItem {
                    scope_name: scope_name.to_string(),
                    grant_status,
                    scope_type,
                };
                if grant_status == 1 {
                    granted.push(parsed);
                } else {
                    ungranted.push(parsed);
                }
            }
            let has_more = data
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let next_token = data
                .get("page_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(ToString::to_string);
            if !has_more {
                break;
            }
            page_token = Some(next_token.ok_or_else(|| {
                BifrostError::Network(
                    "Feishu application scopes response has_more without page_token".to_string(),
                )
            })?);
        }

        granted.sort_by(|a, b| a.scope_name.cmp(&b.scope_name));
        ungranted.sort_by(|a, b| a.scope_name.cmp(&b.scope_name));
        Ok(FeishuApplicationScopes { granted, ungranted })
    }

    /// Create a Feishu chat via `POST /open-apis/im/v1/chats?user_id_type=open_id`.
    ///
    /// Supports inviting explicit members (`user_id_list`), setting `owner_id`,
    /// optional `set_bot_manager=true`, and idempotency `uuid`.
    pub async fn create_chat(
        &self,
        config: &ImProviderConfig,
        request: &FeishuCreateChatRequest,
    ) -> Result<super::FeishuCreatedChat> {
        let name = request.name.trim();
        if name.is_empty() {
            return Err(BifrostError::Config(
                "Feishu create_chat name must not be empty".to_string(),
            ));
        }
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;

        let mut url = format!("{base_url}/im/v1/chats?user_id_type=open_id");
        if request.set_bot_manager {
            url.push_str("&set_bot_manager=true");
        }
        if let Some(uuid) = request
            .uuid
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            url.push_str(&format!("&uuid={}", urlencoding::encode(uuid)));
        }

        let mut deduped_users: Vec<String> = Vec::new();
        for user_id in &request.user_id_list {
            let trimmed = user_id.trim();
            if !trimmed.is_empty() && !deduped_users.iter().any(|existing| existing == trimmed) {
                deduped_users.push(trimmed.to_string());
            }
        }

        let chat_mode = if request.chat_mode.trim().is_empty() {
            "group"
        } else {
            request.chat_mode.trim()
        };
        let chat_type = if request.chat_type.trim().is_empty() {
            "private"
        } else {
            request.chat_type.trim()
        };

        let mut body = serde_json::json!({
            "name": name,
            "chat_mode": chat_mode,
            "chat_type": chat_type,
        });
        if let Some(description) = request
            .description
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            body["description"] = serde_json::json!(description);
        }
        if let Some(owner_id) = request
            .owner_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            body["owner_id"] = serde_json::json!(owner_id);
        }
        if !deduped_users.is_empty() {
            body["user_id_list"] = serde_json::json!(deduped_users);
        }
        if let Some(group_message_type) = request
            .group_message_type
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            body["group_message_type"] = serde_json::json!(group_message_type);
        }

        let response = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!("Feishu create_chat request failed: {error}"))
            })?;
        let request_id = response
            .headers()
            .get("x-tt-logid")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let value: Value = response.json().await.map_err(|error| {
            BifrostError::Network(format!("Feishu create_chat response parse failed: {error}"))
        })?;
        let code = value
            .get("code")
            .and_then(Value::as_i64)
            .unwrap_or_default();
        if code != 0 {
            let message = value
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            let request_suffix = request_id
                .as_deref()
                .map(|id| format!(", request_id={id}"))
                .unwrap_or_default();
            let lower = message.to_ascii_lowercase();
            let scope_hint = if code == 99991672
                || lower.contains("scope")
                || lower.contains("permission")
                || lower.contains("im:chat")
            {
                " (missing Feishu scope: grant im:chat:create or im:chat and republish the app)"
            } else {
                ""
            };
            return Err(BifrostError::Network(format!(
                "Feishu create_chat failed: code={code}, msg={message}{request_suffix}{scope_hint}"
            )));
        }
        let data = value.get("data").unwrap_or(&value);
        let chat_id = data
            .get("chat_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                BifrostError::Network("Feishu create_chat response missing chat_id".to_string())
            })?
            .to_string();
        let response_name = data
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(name)
            .to_string();
        Ok(super::FeishuCreatedChat {
            chat_id,
            name: response_name,
        })
    }

    /// Best-effort lookup of a user's display name via
    /// `GET /open-apis/contact/v3/users/:open_id?user_id_type=open_id`.
    pub async fn fetch_user_display_name(
        &self,
        config: &ImProviderConfig,
        open_id: &str,
    ) -> Result<Option<String>> {
        let open_id = open_id.trim();
        if open_id.is_empty() {
            return Ok(None);
        }
        let base_url = Self::base_url(config);
        let app_secret = config.secret_ref.as_deref().unwrap_or_default();
        let token = self.get_tenant_token(config, app_secret).await?;
        let url = format!(
            "{base_url}/contact/v3/users/{}?user_id_type=open_id",
            urlencoding::encode(open_id)
        );
        let response = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .map_err(|error| {
                BifrostError::Network(format!(
                    "Feishu fetch_user_display_name request failed: {error}"
                ))
            })?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let value: Value = response.json().await.map_err(|error| {
            BifrostError::Network(format!(
                "Feishu fetch_user_display_name parse failed: {error}"
            ))
        })?;
        if value.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
            return Ok(None);
        }
        let name = value
            .pointer("/data/user/name")
            .or_else(|| value.pointer("/data/user/en_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string);
        Ok(name)
    }
}

fn parse_chat_summary(value: &Value) -> Option<FeishuChatSummary> {
    let opt_str = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
    };
    let chat_id = opt_str("chat_id")?;
    Some(FeishuChatSummary {
        chat_id,
        name: opt_str("name"),
        description: opt_str("description"),
        owner_id: opt_str("owner_id"),
        owner_id_type: opt_str("owner_id_type"),
        chat_status: opt_str("chat_status"),
        external: value
            .get("external")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn parse_chat_member(value: &Value) -> Option<FeishuChatMember> {
    let opt_str = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string)
    };
    let member_id = opt_str("member_id")?;
    Some(FeishuChatMember {
        member_id,
        member_id_type: opt_str("member_id_type"),
        name: opt_str("name"),
        tenant_key: opt_str("tenant_key"),
    })
}
