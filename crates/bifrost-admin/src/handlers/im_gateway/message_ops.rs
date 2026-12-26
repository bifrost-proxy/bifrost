use super::*;
use crate::im_gateway::feishu::{is_self_bot_reaction, FeishuRecallErrorKind, FeishuRecallFailure};

#[derive(Debug, Deserialize)]
struct EditMessageRequest {
    #[serde(default)]
    provider_id: Option<String>,
    kind: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    card: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct AddReactionRequest {
    #[serde(default)]
    provider_id: Option<String>,
    emoji_type: String,
}

#[derive(Debug, Deserialize)]
struct ForwardMessageRequest {
    #[serde(default)]
    provider_id: Option<String>,
    message_id: String,
    #[serde(default)]
    destination: Option<SendDestinationRequest>,
    #[serde(default)]
    target_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MergeForwardRequest {
    #[serde(default)]
    provider_id: Option<String>,
    message_ids: Vec<String>,
    #[serde(default)]
    destination: Option<SendDestinationRequest>,
    #[serde(default)]
    target_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ForwardThreadRequest {
    #[serde(default)]
    pub(super) provider_id: Option<String>,
    #[serde(default)]
    pub(super) destination: Option<SendDestinationRequest>,
    #[serde(default)]
    pub(super) target_id: Option<String>,
}

pub(super) fn resolve_feishu_provider(
    service: &ImGatewayService,
    explicit_provider_id: Option<&str>,
) -> std::result::Result<ImProviderConfig, Response<BoxBody>> {
    let explicit = explicit_provider_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let provider = if let Some(provider_id) = explicit {
        service.provider_store.get(provider_id).ok_or_else(|| {
            error_response(
                StatusCode::NOT_FOUND,
                &format!("Provider '{provider_id}' not found"),
            )
        })?
    } else {
        let candidates: Vec<ImProviderConfig> = service
            .provider_store
            .list()
            .into_iter()
            .filter(|p| p.enabled && p.provider_type == ImProviderType::Feishu)
            .collect();
        match candidates.len() {
            0 => {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "No enabled Feishu IM provider found; specify provider_id explicitly",
                ));
            }
            1 => candidates.into_iter().next().unwrap(),
            _ => {
                let ids = candidates
                    .iter()
                    .map(|p| p.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "Multiple enabled Feishu providers found ({ids}); specify provider_id"
                    ),
                ));
            }
        }
    };

    if !provider.enabled {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{}' is disabled", provider.id),
        ));
    }
    if provider.provider_type != ImProviderType::Feishu {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            &format!(
                "Provider '{}' has type '{:?}', which does not support this Feishu IM operation",
                provider.id, provider.provider_type
            ),
        ));
    }
    Ok(provider)
}

pub(super) fn resolve_forward_destination(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    destination: Option<SendDestinationRequest>,
    target_id: Option<&str>,
) -> std::result::Result<(String, String, String), Response<BoxBody>> {
    let dest = destination.or_else(|| {
        target_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|tid| {
                if matches!(tid, "__owner__" | "owner") {
                    SendDestinationRequest::Owner
                } else {
                    SendDestinationRequest::Target {
                        target_id: tid.to_string(),
                    }
                }
            })
    });
    let Some(dest) = dest else {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "destination is required (owner, target, or direct receive_id_type + receive_id)",
        ));
    };
    match dest {
        SendDestinationRequest::Owner => {
            let owner = provider
                .owner_open_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("Provider '{}' has no owner_open_id configured", provider.id),
                    )
                })?;
            Ok((
                "open_id".to_string(),
                owner.to_string(),
                "owner".to_string(),
            ))
        }
        SendDestinationRequest::Target { target_id } => {
            let target = service.target_store.get(&target_id).ok_or_else(|| {
                error_response(
                    StatusCode::NOT_FOUND,
                    &format!("Target '{target_id}' not found"),
                )
            })?;
            if target.provider_id != provider.id {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "Target '{target_id}' does not belong to provider '{}'",
                        provider.id
                    ),
                ));
            }
            if !target.enabled {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Target '{target_id}' is disabled"),
                ));
            }
            Ok((
                target.receive_id_type,
                target.receive_id,
                format!("target:{target_id}"),
            ))
        }
        SendDestinationRequest::Direct {
            receive_id_type,
            receive_id,
        } => {
            let receive_id_type = receive_id_type.trim();
            let receive_id = receive_id.trim();
            if receive_id_type.is_empty() || receive_id.is_empty() {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    "direct destination requires non-empty receive_id_type and receive_id",
                ));
            }
            if !matches!(
                receive_id_type,
                "chat_id" | "open_id" | "user_id" | "union_id" | "email" | "thread_id"
            ) {
                return Err(error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("unsupported receive_id_type '{receive_id_type}'"),
                ));
            }
            Ok((
                receive_id_type.to_string(),
                receive_id.to_string(),
                format!("{receive_id_type}:{receive_id}"),
            ))
        }
    }
}

pub(super) fn decode_safe_path_segment(
    raw: &str,
    field_name: &str,
) -> std::result::Result<String, Response<BoxBody>> {
    let decoded = urlencoding::decode(raw)
        .map_err(|_| {
            error_response(
                StatusCode::BAD_REQUEST,
                &format!("invalid URL encoding in {field_name}"),
            )
        })?
        .into_owned();
    let trimmed = decoded.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains("..")
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            &format!("invalid {field_name}: must not contain path separators, query/fragment characters, '..' or whitespace"),
        ));
    }
    Ok(trimmed.to_string())
}

pub(super) async fn handle_message_ops(
    req: Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');
    if rest == "/forward" {
        return handle_forward_message(req, service).await;
    }
    if rest == "/merge-forward" {
        return handle_merge_forward(req, service).await;
    }

    let Some(stripped) = rest.strip_prefix('/') else {
        return error_response(StatusCode::NOT_FOUND, "Message endpoint not found");
    };
    let segments: Vec<&str> = stripped.split('/').collect();
    match segments.as_slice() {
        [message_id] if !message_id.is_empty() => {
            let message_id = match decode_safe_path_segment(message_id, "message_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::GET => handle_read_message(&req, service, &message_id).await,
                Method::DELETE => handle_recall_message(&req, service, &message_id).await,
                Method::PATCH => handle_edit_message(req, service, &message_id).await,
                _ => method_not_allowed(),
            }
        }
        [message_id, "reactions"] if !message_id.is_empty() => {
            let message_id = match decode_safe_path_segment(message_id, "message_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::POST => handle_add_reaction(req, service, &message_id).await,
                Method::GET => handle_list_reactions(&req, service, &message_id).await,
                Method::DELETE => handle_delete_reaction_by_emoji(&req, service, &message_id).await,
                _ => method_not_allowed(),
            }
        }
        [message_id, "reactions", reaction_id]
            if !message_id.is_empty() && !reaction_id.is_empty() =>
        {
            let message_id = match decode_safe_path_segment(message_id, "message_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let reaction_id = match decode_safe_path_segment(reaction_id, "reaction_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::DELETE => {
                    handle_delete_reaction(&req, service, &message_id, &reaction_id).await
                }
                _ => method_not_allowed(),
            }
        }
        [message_id, "resources", file_key] if !message_id.is_empty() && !file_key.is_empty() => {
            let message_id = match decode_safe_path_segment(message_id, "message_id") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let file_key = match decode_safe_path_segment(file_key, "file_key") {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            match *req.method() {
                Method::GET => {
                    handle_download_media_resource(&req, service, &message_id, &file_key).await
                }
                _ => method_not_allowed(),
            }
        }
        _ => error_response(StatusCode::NOT_FOUND, "Message endpoint not found"),
    }
}

fn parse_bool_param(params: &HashMap<String, String>, key: &str, default: bool) -> bool {
    params
        .get(key)
        .map(|value| match value.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" => true,
            "0" | "false" | "no" => false,
            _ => default,
        })
        .unwrap_or(default)
}

async fn handle_recall_message(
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
    let allow_non_self = parse_bool_param(&params, "allow_non_self", false);
    let feishu = service.connection_manager.feishu_provider().clone();

    let (verified_sender, is_self_message, sender_detail) =
        verify_recall_sender(service, &feishu, &provider, message_id).await;

    if !is_self_message {
        if !allow_non_self {
            return json_response_with_status(
                StatusCode::FORBIDDEN,
                &serde_json::json!({
                    "status": "rejected",
                    "provider_id": provider.id,
                    "message_id": message_id,
                    "recalled": false,
                    "verified_sender": verified_sender,
                    "error": format!(
                        "Refusing to recall message not sent by this bot ({sender_detail}). By default only self-sent bot messages can be recalled; pass --allow-non-self only when explicitly authorized and enabled in provider config."
                    ),
                }),
            );
        }
        if !provider.allows_non_self_recall() {
            return json_response_with_status(
                StatusCode::FORBIDDEN,
                &serde_json::json!({
                    "status": "rejected",
                    "provider_id": provider.id,
                    "message_id": message_id,
                    "recalled": false,
                    "verified_sender": verified_sender,
                    "error": format!(
                        "Non-self recall is disabled by provider '{}' configuration (agent_config.allow_non_self_recall=false); refusing --allow-non-self override ({sender_detail}).",
                        provider.id
                    ),
                }),
            );
        }
    }

    let final_verified_sender = if is_self_message {
        verified_sender
    } else {
        "non_self_override"
    };

    match feishu.recall_message_detailed(&provider, message_id).await {
        Ok(()) => {
            record_recall_audit(service, &provider.id, message_id, final_verified_sender);
            info!(
                provider_id = %provider.id,
                message_id = %message_id,
                verified_sender = final_verified_sender,
                "recalled Feishu message via Admin API"
            );
            json_response(&serde_json::json!({
                "status": "success",
                "provider_id": provider.id,
                "message_id": message_id,
                "recalled": true,
                "verified_sender": final_verified_sender,
            }))
        }
        Err(failure) => {
            if failure.kind == FeishuRecallErrorKind::AlreadyRecalled {
                let _ = service
                    .message_log_store
                    .mark_recalled(&provider.id, message_id);
            }
            recall_failure_response(&provider.id, message_id, final_verified_sender, failure)
        }
    }
}

async fn verify_recall_sender(
    service: &ImGatewayService,
    feishu: &crate::im_gateway::feishu::FeishuProvider,
    provider: &ImProviderConfig,
    message_id: &str,
) -> (&'static str, bool, String) {
    if let Some(direction) = service
        .message_log_store
        .find_message_direction(&provider.id, message_id)
    {
        return match direction {
            MessageDirection::Outbound => (
                "self_bot",
                true,
                "matched local outbound bot message log".to_string(),
            ),
            MessageDirection::Inbound => (
                "non_self_inbound",
                false,
                "matched local inbound user message log".to_string(),
            ),
        };
    }

    match feishu.fetch_message(provider, message_id).await {
        Ok(fetched) => {
            let sender_type = fetched.sender_type.as_deref().unwrap_or("unknown");
            let app_id_matches = provider
                .app_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some_and(|app_id| fetched.sender_id == app_id);
            let is_app_sender = sender_type.eq_ignore_ascii_case("app");
            if is_app_sender && app_id_matches {
                return (
                    "self_bot",
                    true,
                    format!("verified remote sender app_id={}", fetched.sender_id),
                );
            }
            if is_app_sender && fetched.sender_id.starts_with("ou_") {
                if let Ok(bot) = feishu.fetch_bot_identity(provider).await {
                    if bot.open_id == fetched.sender_id {
                        return (
                            "self_bot",
                            true,
                            format!("verified remote sender bot open_id={}", fetched.sender_id),
                        );
                    }
                }
            }
            (
                "non_self",
                false,
                format!("sender_type={sender_type}, sender_id={}", fetched.sender_id),
            )
        }
        Err(error) => (
            "unverified",
            false,
            format!("unable to verify sender from Feishu API: {error}"),
        ),
    }
}

fn record_recall_audit(
    service: &ImGatewayService,
    provider_id: &str,
    message_id: &str,
    verified_sender: &str,
) {
    let updated = service
        .message_log_store
        .mark_recalled(provider_id, message_id)
        .unwrap_or(false);
    if !updated {
        let _ = service.message_log_store.add(ImMessageLog {
            id: uuid_short(),
            provider_id: provider_id.to_string(),
            direction: MessageDirection::Outbound,
            status: MessageStatus::Recalled,
            timestamp: now_ms(),
            target_id: None,
            target_name: None,
            message_id: Some(message_id.to_string()),
            msg_type: Some("recall".to_string()),
            content_preview: Some(format!("[recalled:{verified_sender}]")),
            content: None,
            trigger: Some("cli:recall".to_string()),
            error: None,
            sender_open_id: None,
            event_id: None,
            reaction_added: None,
        });
    }
}

fn recall_failure_response(
    provider_id: &str,
    message_id: &str,
    verified_sender: &str,
    failure: FeishuRecallFailure,
) -> Response<BoxBody> {
    let status = match failure.kind {
        FeishuRecallErrorKind::AlreadyRecalled | FeishuRecallErrorKind::TimeoutExpired => {
            StatusCode::CONFLICT
        }
        FeishuRecallErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        FeishuRecallErrorKind::ApiError => StatusCode::BAD_GATEWAY,
    };
    json_response_with_status(
        status,
        &serde_json::json!({
            "status": "error",
            "provider_id": provider_id,
            "message_id": message_id,
            "recalled": false,
            "verified_sender": verified_sender,
            "error_kind": failure.kind,
            "error_code": failure.code,
            "error": failure.message,
        }),
    )
}

async fn handle_edit_message(
    req: Request<Incoming>,
    service: &ImGatewayService,
    message_id: &str,
) -> Response<BoxBody> {
    let body: EditMessageRequest = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let provider = match resolve_feishu_provider(service, body.provider_id.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let feishu = service.connection_manager.feishu_provider().clone();
    let kind = body.kind.trim().to_ascii_lowercase();
    match kind.as_str() {
        "text" | "post" => {
            let Some(text) = body.text.as_deref() else {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("edit kind '{kind}' requires 'text'"),
                );
            };
            if text.trim().is_empty() {
                return error_response(StatusCode::BAD_REQUEST, "edit text must not be empty");
            }
            match feishu
                .edit_text_or_post_message(&provider, message_id, &kind, text)
                .await
            {
                Ok(result) => json_response(&serde_json::json!({
                    "status": "success",
                    "provider_id": provider.id,
                    "message_id": result.message_id,
                    "kind": result.kind,
                    "updated": result.updated,
                })),
                Err(error) => map_bifrost_error(error),
            }
        }
        "card" => {
            let Some(card) = body.card else {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "edit kind 'card' requires 'card' JSON object",
                );
            };
            if !card.is_object() {
                return error_response(StatusCode::BAD_REQUEST, "'card' must be a JSON object");
            }
            match feishu.patch_card(&provider, message_id, card).await {
                Ok(()) => json_response(&serde_json::json!({
                    "status": "success",
                    "provider_id": provider.id,
                    "message_id": message_id,
                    "kind": "card",
                    "updated": true,
                })),
                Err(error) => map_bifrost_error(
                    crate::im_gateway::feishu::translate_feishu_patch_card_error(error),
                ),
            }
        }
        other => error_response(
            StatusCode::BAD_REQUEST,
            &format!("unsupported edit kind '{other}'; expected one of: text, post, card"),
        ),
    }
}

async fn handle_read_message(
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
    let expand_forward = parse_bool_param(&params, "expand_forward", true);
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .fetch_message_with_options(&provider, message_id, expand_forward)
        .await
    {
        Ok(message) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "expand_forward": expand_forward,
            "message": message,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_add_reaction(
    req: Request<Incoming>,
    service: &ImGatewayService,
    message_id: &str,
) -> Response<BoxBody> {
    let body: AddReactionRequest = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let emoji_type = body.emoji_type.trim();
    if emoji_type.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "emoji_type is required");
    }
    let provider = match resolve_feishu_provider(service, body.provider_id.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .add_reaction_returning_id(&provider, message_id, emoji_type)
        .await
    {
        Ok(reaction_id) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "message_id": message_id,
            "emoji_type": emoji_type,
            "reaction_id": reaction_id,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_list_reactions(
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
    let emoji = params
        .get("emoji")
        .or_else(|| params.get("reaction_type"))
        .map(String::as_str);
    let self_only = parse_bool_param(&params, "self_only", false);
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
        .list_reactions(&provider, message_id, emoji, page_size, page_token)
        .await
    {
        Ok(mut page) => {
            if self_only {
                let app_id = provider
                    .app_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                page.items.retain(|item| is_self_bot_reaction(item, app_id));
            }
            json_response(&serde_json::json!({
                "status": "success",
                "provider_id": provider.id,
                "message_id": message_id,
                "self_only": self_only,
                "items": page.items,
                "has_more": page.has_more,
                "page_token": page.page_token,
            }))
        }
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_delete_reaction(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    message_id: &str,
    reaction_id: &str,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .delete_reaction(&provider, message_id, reaction_id)
        .await
    {
        Ok(()) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "message_id": message_id,
            "reaction_id": reaction_id,
            "deleted": true,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_delete_reaction_by_emoji(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    message_id: &str,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let Some(emoji) = params
        .get("emoji")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "emoji query parameter is required when deleting reaction without reaction_id",
        );
    };
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let feishu = service.connection_manager.feishu_provider().clone();
    let reaction_id = match feishu
        .find_latest_self_reaction_id(&provider, message_id, emoji)
        .await
    {
        Ok(Some(rid)) => rid,
        Ok(None) => {
            return error_response(
                StatusCode::NOT_FOUND,
                &format!(
                    "No self-bot reaction with emoji '{emoji}' found on message '{message_id}'"
                ),
            );
        }
        Err(error) => return map_bifrost_error(error),
    };
    match feishu
        .delete_reaction(&provider, message_id, &reaction_id)
        .await
    {
        Ok(()) => json_response(&serde_json::json!({
            "status": "success",
            "provider_id": provider.id,
            "message_id": message_id,
            "emoji_type": emoji,
            "reaction_id": reaction_id,
            "deleted": true,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_download_media_resource(
    req: &Request<Incoming>,
    service: &ImGatewayService,
    message_id: &str,
    file_key: &str,
) -> Response<BoxBody> {
    let params = parse_query_params(req.uri().query().unwrap_or_default());
    let provider =
        match resolve_feishu_provider(service, params.get("provider_id").map(String::as_str)) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
    let resource_type = params
        .get("type")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let feishu = service.connection_manager.feishu_provider().clone();
    let result = match resource_type.as_str() {
        "image" => {
            feishu
                .download_message_image_resource(&provider, message_id, file_key)
                .await
        }
        "file" => {
            feishu
                .download_message_file_resource(&provider, message_id, file_key)
                .await
        }
        other => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("query parameter 'type' must be 'image' or 'file', got '{other}'"),
            );
        }
    };
    match result {
        Ok((content_type, bytes)) => Response::builder()
            .status(StatusCode::OK)
            .header("Content-Type", content_type)
            .header("X-Bifrost-Resource-Bytes", bytes.len().to_string())
            .header("X-Bifrost-Provider-Id", provider.id)
            .body(full_body(bytes))
            .unwrap(),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_forward_message(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let body: ForwardMessageRequest = match read_body_json(req).await {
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
    let (receive_id_type, receive_id, dest_label) = match resolve_forward_destination(
        service,
        &provider,
        body.destination,
        body.target_id.as_deref(),
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .forward_message(&provider, message_id, &receive_id_type, &receive_id)
        .await
    {
        Ok(sent) => json_response(&serde_json::json!({
            "status": "success",
            "mode": "single",
            "provider_id": provider.id,
            "source_message_id": message_id,
            "destination": dest_label,
            "message_id": sent.message_id,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

async fn handle_merge_forward(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let body: MergeForwardRequest = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if body.message_ids.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "message_ids must contain at least one message_id",
        );
    }
    let provider = match resolve_feishu_provider(service, body.provider_id.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let (receive_id_type, receive_id, dest_label) = match resolve_forward_destination(
        service,
        &provider,
        body.destination,
        body.target_id.as_deref(),
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .merge_forward_messages(&provider, &body.message_ids, &receive_id_type, &receive_id)
        .await
    {
        Ok(sent) => json_response(&serde_json::json!({
            "status": "success",
            "mode": "merge",
            "provider_id": provider.id,
            "source_message_ids": body.message_ids,
            "destination": dest_label,
            "message_id": sent.message_id,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

pub(super) async fn handle_forward_thread(
    req: Request<Incoming>,
    service: &ImGatewayService,
    thread_id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let body: ForwardThreadRequest = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let provider = match resolve_feishu_provider(service, body.provider_id.as_deref()) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let (receive_id_type, receive_id, dest_label) = match resolve_forward_destination(
        service,
        &provider,
        body.destination,
        body.target_id.as_deref(),
    ) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let feishu = service.connection_manager.feishu_provider().clone();
    match feishu
        .forward_thread(&provider, thread_id, &receive_id_type, &receive_id)
        .await
    {
        Ok(sent) => json_response(&serde_json::json!({
            "status": "success",
            "mode": "thread",
            "provider_id": provider.id,
            "source_thread_id": thread_id,
            "destination": dest_label,
            "message_id": sent.message_id,
        })),
        Err(error) => map_bifrost_error(error),
    }
}

pub(super) fn map_bifrost_error(error: bifrost_core::BifrostError) -> Response<BoxBody> {
    match error {
        bifrost_core::BifrostError::Config(msg) | bifrost_core::BifrostError::Parse(msg) => {
            error_response(StatusCode::BAD_REQUEST, &msg)
        }
        bifrost_core::BifrostError::NotFound(msg) => error_response(StatusCode::NOT_FOUND, &msg),
        other => error_response(StatusCode::BAD_GATEWAY, &other.to_string()),
    }
}
