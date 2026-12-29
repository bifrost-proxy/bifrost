use super::message_ops::{
    decode_safe_path_segment, handle_forward_thread, map_bifrost_error, resolve_feishu_provider,
};
use super::*;
use crate::im_gateway::feishu::{
    FeishuContainerMessagesQuery, DEFAULT_CHAT_LIST_PAGE_SIZE, DEFAULT_CHAT_MEMBERS_LIMIT,
    DEFAULT_CONTAINER_FETCH_LIMIT, MAX_CHAT_LIST_PAGE_SIZE, MAX_CHAT_MEMBERS_LIMIT,
    MAX_CONTAINER_FETCH_LIMIT,
};

#[derive(Debug, Deserialize)]
struct CreatePinRequest {
    #[serde(default)]
    provider_id: Option<String>,
    message_id: String,
}

pub(super) async fn handle_chats(
    req: Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return match *req.method() {
            Method::GET => handle_list_chats(&req, service).await,
            _ => method_not_allowed(),
        };
    }

    let Some(stripped) = rest.strip_prefix('/') else {
        return error_response(StatusCode::NOT_FOUND, "Chat endpoint not found");
    };
    let segments: Vec<&str> = stripped.split('/').collect();
    match segments.as_slice() {
        [chat_id] if !chat_id.is_empty() => {
            let chat_id = match decode_safe_path_segment(chat_id, "chat_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::GET => handle_chat_info(&req, service, &chat_id).await,
                _ => method_not_allowed(),
            }
        }
        [chat_id, "members"] if !chat_id.is_empty() => {
            let chat_id = match decode_safe_path_segment(chat_id, "chat_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::GET => handle_chat_members(&req, service, &chat_id).await,
                _ => method_not_allowed(),
            }
        }
        [chat_id, "messages"] if !chat_id.is_empty() => {
            let chat_id = match decode_safe_path_segment(chat_id, "chat_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::GET => {
                    handle_container_messages(&req, service, "chat", &chat_id, "desc").await
                }
                _ => method_not_allowed(),
            }
        }
        _ => error_response(StatusCode::NOT_FOUND, "Chat endpoint not found"),
    }
}

pub(super) async fn handle_threads(
    req: Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');
    let Some(stripped) = rest.strip_prefix('/') else {
        return error_response(StatusCode::NOT_FOUND, "Thread endpoint not found");
    };
    let segments: Vec<&str> = stripped.split('/').collect();
    match segments.as_slice() {
        [thread_id, "messages"] if !thread_id.is_empty() => {
            let thread_id = match decode_safe_path_segment(thread_id, "thread_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::GET => {
                    handle_container_messages(&req, service, "thread", &thread_id, "asc").await
                }
                _ => method_not_allowed(),
            }
        }
        [thread_id, "forward"] if !thread_id.is_empty() => {
            let thread_id = match decode_safe_path_segment(thread_id, "thread_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            handle_forward_thread(req, service, &thread_id).await
        }
        _ => error_response(StatusCode::NOT_FOUND, "Thread endpoint not found"),
    }
}

pub(super) async fn handle_pins(
    req: Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return match *req.method() {
            Method::GET => handle_list_pins(&req, service).await,
            Method::POST => handle_create_pin(req, service).await,
            _ => method_not_allowed(),
        };
    }
    if let Some(message_id) = rest.strip_prefix('/') {
        if !message_id.is_empty() && !message_id.contains('/') {
            let message_id = match decode_safe_path_segment(message_id, "message_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            return match *req.method() {
                Method::DELETE => handle_delete_pin(&req, service, &message_id).await,
                _ => method_not_allowed(),
            };
        }
    }
    error_response(StatusCode::NOT_FOUND, "Pin endpoint not found")
}

pub(super) async fn handle_provider_scopes(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    provider_id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::GET {
        return method_not_allowed();
    }
    let provider = match resolve_feishu_provider(service, Some(provider_id)) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu.list_application_scopes(&provider).await {
        Ok(scopes) => {
            let dm_policy = provider.effective_non_owner_dm_policy();
            let create_group_scope_required =
                dm_policy == crate::im_gateway::types::NonOwnerDmPolicy::CreateGroup;
            let create_group_scope_granted = scopes.has_chat_create_scope();
            json_response(&serde_json::json!({
                "status": "success",
                "provider_id": provider.id,
                "app_id": provider.app_id,
                "non_owner_dm_policy": dm_policy,
                "create_group_scope_required": create_group_scope_required,
                "create_group_scope_granted": create_group_scope_granted,
                "required_create_group_scopes": crate::im_gateway::feishu::REQUIRED_CHAT_CREATE_SCOPES,
                "granted_count": scopes.granted.len(),
                "ungranted_count": scopes.ungranted.len(),
                "granted": scopes.granted,
                "ungranted": scopes.ungranted,
            }))
        }
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_list_chats(
    req: &Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let page_size = match params.get("page_size") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(v) if (1..=MAX_CHAT_LIST_PAGE_SIZE).contains(&v) => Some(v),
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "page_size must be an integer between 1 and {MAX_CHAT_LIST_PAGE_SIZE}"
                    ),
                );
            }
        },
        None => Some(DEFAULT_CHAT_LIST_PAGE_SIZE),
    };
    let page_token = params.get("page_token").map(String::as_str);
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu.list_chats(&provider, page_size, page_token).await {
        Ok(page) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "items": page.items,
            "has_more": page.has_more,
            "page_token": page.page_token,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_chat_info(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    chat_id: &str,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu.fetch_chat_info(&provider, chat_id).await {
        Ok(info) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "chat": info,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_chat_members(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    chat_id: &str,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let limit = match params.get("limit") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(v) if (1..=MAX_CHAT_MEMBERS_LIMIT).contains(&v) => v,
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("limit must be an integer between 1 and {MAX_CHAT_MEMBERS_LIMIT}"),
                );
            }
        },
        None => DEFAULT_CHAT_MEMBERS_LIMIT,
    };
    let page_token = params.get("page_token").map(String::as_str);
    let contains = params.get("contains").map(String::as_str);
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .list_chat_members(&provider, chat_id, Some(limit), page_token, contains)
        .await
    {
        Ok(page) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "chat_id": page.chat_id,
            "items": page.items,
            "member_total": page.member_total,
            "has_more": page.has_more,
            "page_token": page.page_token,
            "contains_open_id": page.contains_open_id,
            "is_member": page.is_member,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

pub(super) fn parse_timestamp_to_unix_secs(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("timestamp must not be empty".to_string());
    }
    if let Ok(num) = trimmed.parse::<i64>() {
        if num < 0 {
            return Err(format!("timestamp must be non-negative: '{trimmed}'"));
        }
        let secs = if num >= 1_000_000_000_000 {
            num / 1000
        } else {
            num
        };
        return Ok(secs.to_string());
    }
    chrono::DateTime::parse_from_rfc3339(trimmed)
        .map(|dt| dt.timestamp().to_string())
        .map_err(|_| {
            format!("invalid timestamp '{trimmed}'; expected RFC3339 (e.g. 2026-12-26T00:00:00Z) or unix seconds")
        })
}

async fn handle_container_messages(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    container_id_type: &str,
    container_id: &str,
    default_sort: &str,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };

    let limit = match params.get("limit") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(v) if (1..=MAX_CONTAINER_FETCH_LIMIT).contains(&v) => v,
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "limit must be an integer between 1 and {MAX_CONTAINER_FETCH_LIMIT} (default {DEFAULT_CONTAINER_FETCH_LIMIT})"
                    ),
                );
            }
        },
        None => DEFAULT_CONTAINER_FETCH_LIMIT,
    };

    let start_time = match params.get("since").or_else(|| params.get("start_time")) {
        Some(raw) => match parse_timestamp_to_unix_secs(raw) {
            Ok(ts) => Some(ts),
            Err(msg) => return error_response(StatusCode::BAD_REQUEST, &msg),
        },
        None => None,
    };
    let end_time = match params.get("until").or_else(|| params.get("end_time")) {
        Some(raw) => match parse_timestamp_to_unix_secs(raw) {
            Ok(ts) => Some(ts),
            Err(msg) => return error_response(StatusCode::BAD_REQUEST, &msg),
        },
        None => None,
    };
    if let (Some(ref start), Some(ref end)) = (&start_time, &end_time) {
        if let (Ok(s), Ok(e)) = (start.parse::<i64>(), end.parse::<i64>()) {
            if s > e {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "'since' timestamp must be less than or equal to 'until'",
                );
            }
        }
    }

    let sort_raw = params
        .get("sort")
        .or_else(|| params.get("sort_type"))
        .map(String::as_str)
        .unwrap_or(default_sort);
    let sort_type = match sort_raw.trim() {
        "asc" | "ByCreateTimeAsc" => "ByCreateTimeAsc",
        "desc" | "ByCreateTimeDesc" => "ByCreateTimeDesc",
        other => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("invalid sort '{other}'; expected 'asc' or 'desc'"),
            );
        }
    };
    let page_token = params.get("page_token").map(String::as_str);

    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .fetch_container_messages(
            &provider,
            &FeishuContainerMessagesQuery {
                container_id_type,
                container_id,
                start_time: start_time.as_deref(),
                end_time: end_time.as_deref(),
                sort_type: Some(sort_type),
                limit: Some(limit),
                page_token,
            },
        )
        .await
    {
        Ok(page) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "container_id_type": page.container_id_type,
            "container_id": page.container_id,
            "limit": limit,
            "sort": if sort_type == "ByCreateTimeDesc" { "desc" } else { "asc" },
            "messages": page.messages,
            "has_more": page.has_more,
            "page_token": page.page_token,
            "truncated": page.truncated,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_create_pin(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    let body: CreatePinRequest = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let message_id = body.message_id.trim();
    if message_id.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "message_id is required");
    }
    let provider = match resolve_feishu_provider(service, body.provider_id.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu.create_pin(&provider, message_id).await {
        Ok(pin) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "pin": pin,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_delete_pin(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    message_id: &str,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu.delete_pin(&provider, message_id).await {
        Ok(()) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "message_id": message_id,
            "deleted": true,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_list_pins(
    req: &Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let Some(chat_id) = params
        .get("chat_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "chat_id query parameter is required",
        );
    };
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let page_size = match params.get("page_size") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(v) if (1..=50).contains(&v) => Some(v),
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "page_size must be an integer between 1 and 50",
                );
            }
        },
        None => None,
    };
    let page_token = params.get("page_token").map(String::as_str);
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .list_pins(&provider, chat_id, None, None, page_size, page_token)
        .await
    {
        Ok(page) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "chat_id": chat_id,
            "items": page.items,
            "has_more": page.has_more,
            "page_token": page.page_token,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

/// Handle Feishu lifecycle/sync events (`message.recalled`,
/// `message.reaction.deleted`, `conversation.updated`) without triggering
/// unwanted LLM turns, while recording them in `event_store` and syncing local
/// recall/chat-name state.
pub(super) fn handle_feishu_lifecycle_sync_event(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    event_store: &ImEventStore,
    group_context_store: &ImGroupContextStore,
    message_log_store: &ImMessageLogStore,
) -> bool {
    match event.event_type.as_str() {
        crate::im_gateway::feishu::MESSAGE_RECALLED_EVENT_TYPE => {
            if let Err(error) = event_store.add(event.clone()) {
                error!(error = %error, "failed to store recalled event");
            }
            if let Some(message_id) = event.source.message_id.as_deref() {
                match message_log_store.mark_recalled(&provider.id, message_id) {
                    Ok(updated) => {
                        info!(
                            provider_id = %provider.id,
                            message_id = %message_id,
                            updated = updated,
                            "processed Feishu message.recalled event"
                        );
                    }
                    Err(error) => {
                        warn!(
                            provider_id = %provider.id,
                            message_id = %message_id,
                            error = %error,
                            "failed to mark local message log recalled"
                        );
                    }
                }
            }
            true
        }
        crate::im_gateway::feishu::MESSAGE_REACTION_DELETED_EVENT_TYPE => {
            if let Err(error) = event_store.add(event.clone()) {
                error!(error = %error, "failed to store reaction.deleted event");
            }
            debug!(
                provider_id = %provider.id,
                message_id = ?event.source.message_id,
                "recorded Feishu message.reaction.deleted event"
            );
            true
        }
        crate::im_gateway::feishu::CHAT_UPDATED_EVENT_TYPE => {
            if let Err(error) = event_store.add(event.clone()) {
                error!(error = %error, "failed to store chat.updated event");
            }
            if let Some(chat_id) = event.source.chat_id.as_deref() {
                if let ImProviderClient::Feishu(feishu) = client {
                    feishu.invalidate_chat_info_cache(provider, chat_id);
                }
                if let Some(new_name) = event
                    .message
                    .as_ref()
                    .and_then(|msg| msg.raw_content.as_ref())
                    .and_then(|raw| raw.pointer("/after_change/name"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = group_context_store.set_chat_name(
                        &provider.id,
                        chat_id,
                        new_name,
                        now_ms(),
                    );
                }
                info!(
                    provider_id = %provider.id,
                    chat_id = %chat_id,
                    "processed Feishu conversation.updated event"
                );
            }
            true
        }
        _ => false,
    }
}
