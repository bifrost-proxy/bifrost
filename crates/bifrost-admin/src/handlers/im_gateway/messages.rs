use super::*;

// ---------------------------------------------------------------------------
// Targets
// ---------------------------------------------------------------------------

pub(super) async fn handle_targets(
    req: Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');

    // GET /targets  |  POST /targets
    if rest.is_empty() {
        return match *req.method() {
            Method::GET => {
                let targets = service.target_store.list();
                json_response(&targets)
            }
            Method::POST => {
                let mut target: ImTarget = match read_body_json(req).await {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
                let now = now_ms();
                if target.created_at == 0 {
                    target.created_at = now;
                }
                target.updated_at = now;
                if let Err(message) = validate_target(service, &target) {
                    return error_response(StatusCode::BAD_REQUEST, &message);
                }
                match service.target_store.add(target) {
                    Ok(()) => json_response(&serde_json::json!({"success": true})),
                    Err(e) => error_response(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            }
            _ => method_not_allowed(),
        };
    }

    // /:id
    if let Some(id_str) = rest.strip_prefix('/') {
        let id = id_str.split('/').next().unwrap_or(id_str);
        if !id.is_empty() && !id.contains('/') {
            return handle_target_by_id(req, service, id).await;
        }
    }

    error_response(StatusCode::NOT_FOUND, "Target endpoint not found")
}

pub(super) async fn handle_target_by_id(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    match *req.method() {
        Method::PATCH => {
            let patch: serde_json::Value = match read_body_json(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let Some(mut existing) = service.target_store.get(id) else {
                return error_response(StatusCode::NOT_FOUND, "Target not found");
            };
            apply_target_patch(&mut existing, &patch);
            if let Err(message) = validate_target(service, &existing) {
                return error_response(StatusCode::BAD_REQUEST, &message);
            }
            match service.target_store.update(existing) {
                Ok(()) => json_response(&serde_json::json!({"success": true})),
                Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }
        Method::DELETE => match service.target_store.delete(id) {
            Ok(()) => json_response(&serde_json::json!({"success": true})),
            Err(e) => error_response(StatusCode::NOT_FOUND, &e.to_string()),
        },
        _ => method_not_allowed(),
    }
}

fn validate_target(
    service: &ImGatewayService,
    target: &ImTarget,
) -> std::result::Result<(), String> {
    if target.id.trim().is_empty() {
        return Err("target id is required".to_string());
    }
    if target.display_name.trim().is_empty() {
        return Err("target display_name is required".to_string());
    }
    if target.receive_id.trim().is_empty() {
        return Err("target receive_id is required".to_string());
    }
    let provider = service
        .provider_store
        .get(&target.provider_id)
        .ok_or_else(|| format!("Provider '{}' not found", target.provider_id))?;
    let capabilities = service
        .provider_client(&provider)
        .send_capabilities(&provider);
    if !capabilities
        .receive_id_types
        .iter()
        .any(|value| value == &target.receive_id_type)
    {
        return Err(format!(
            "receive_id_type '{}' is not supported by provider '{}'; supported: {}",
            target.receive_id_type,
            provider.id,
            capabilities.receive_id_types.join(", ")
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, serde::Serialize)]
pub(crate) struct SendMessageRequest {
    #[serde(default)]
    pub(super) require_native: bool,
    #[serde(default)]
    pub(super) provider_id: Option<String>,
    #[serde(default)]
    pub(super) target_id: Option<String>,
    #[serde(default = "default_msg_type")]
    pub(super) msg_type: String,
    #[serde(default)]
    pub(super) content: serde_json::Value,
    #[serde(default)]
    pub(super) text: Option<String>,
    #[serde(default)]
    pub(super) card: Option<serde_json::Value>,
    #[serde(default)]
    pub(super) image: Option<SendImageRequest>,
    #[serde(default)]
    pub(super) rich_card: Option<SendRichCardRequest>,
    #[serde(default)]
    pub(super) destination: Option<SendDestinationRequest>,
    #[serde(default)]
    pub(super) parts: Vec<SendPartRequest>,
    #[serde(default)]
    pub(super) reply_to_message_id: Option<String>,
    #[serde(default)]
    pub(super) reply_in_thread: bool,
    #[serde(default)]
    pub(super) idempotency_key: Option<String>,
    #[serde(default, alias = "followUps")]
    pub(super) follow_ups: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub(super) enum SendDestinationRequest {
    Owner,
    Target {
        target_id: String,
    },
    Direct {
        receive_id_type: String,
        receive_id: String,
    },
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum SendPartRequest {
    Quote {
        text: String,
    },
    Card {
        card: serde_json::Value,
    },
    Video {
        file_key: String,
    },
    Audio {
        file_key: String,
    },
    Progress {
        task_id: String,
        run_id: String,
        #[serde(default)]
        tool_id: Option<String>,
        #[serde(default)]
        tool_name: Option<String>,
        state: String,
    },
    Text {
        text: String,
    },
    Post {
        text: String,
    },
    Markdown {
        text: String,
    },
    Image {
        image_key: String,
    },
    File {
        file_key: String,
        #[serde(default)]
        file_name: Option<String>,
    },
    NativeCard {
        card: serde_json::Value,
    },
}

impl SendPartRequest {
    fn kind(&self) -> &'static str {
        match self {
            Self::Quote { .. } => "quote",
            Self::Card { .. } => "card",
            Self::Audio { .. } => "audio",
            Self::Video { .. } => "video",
            Self::Progress { tool_id, .. } => {
                if tool_id.is_some() {
                    "tool_progress"
                } else {
                    "status"
                }
            }
            Self::Text { .. } => "text",
            Self::Post { .. } => "post",
            Self::Markdown { .. } => "markdown",
            Self::Image { .. } => "image",
            Self::File { .. } => "file",
            Self::NativeCard { .. } => "native_card",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct SendPartReceipt {
    pub(super) index: usize,
    pub(super) requested_kind: String,
    pub(super) delivered_kind: String,
    pub(super) status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct SendBundleResponse {
    pub(super) bundle_id: String,
    pub(super) provider_id: String,
    pub(super) destination: String,
    pub(super) status: String,
    pub(super) receipts: Vec<SendPartReceipt>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub(super) struct SendImageRequest {
    #[serde(default)]
    pub(super) image_key: Option<String>,
    #[serde(default)]
    pub(super) data_base64: Option<String>,
    #[serde(default)]
    pub(super) file_name: Option<String>,
    #[serde(default)]
    pub(super) mime_type: Option<String>,
    #[serde(default = "default_feishu_image_type")]
    pub(super) image_type: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
pub(super) struct SendRichCardRequest {
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) text: Option<String>,
    #[serde(default)]
    pub(super) image_key: Option<String>,
    #[serde(default)]
    pub(super) image: Option<SendImageRequest>,
    #[serde(default)]
    pub(super) image_alt: Option<String>,
}

pub(super) fn default_msg_type() -> String {
    "interactive".to_string()
}

pub(super) fn default_feishu_image_type() -> String {
    "message".to_string()
}

pub(super) async fn handle_messages_send(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    handle_messages_send_with_delegation(req, service, true).await
}

#[cfg(test)]
pub(super) async fn handle_messages_send_in_process(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    handle_messages_send_with_delegation(req, service, false).await
}

async fn handle_messages_send_with_delegation(
    req: Request<Incoming>,
    service: &ImGatewayService,
    delegate_to_worker: bool,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }

    let body: SendMessageRequest = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    if delegate_to_worker
        && crate::worker_runtime::worker_execution_enabled(
            crate::worker_runtime::WorkerKind::ImGateway,
        )
        && !crate::worker_runtime::im_gateway::is_im_gateway_worker_process()
    {
        return crate::worker_runtime::im_gateway::send_message(body).await;
    }

    handle_messages_send_body(service, body).await
}

/// Strips disallowed C0 control characters (including `\x07` BEL, `\x08` BS, `\x00` NUL, etc.)
/// and ASCII DEL (`\x7F`) from outbound IM text while strictly preserving `\n`, `\r`, `\t`,
/// printable ASCII, Markdown syntax, and all UTF-8 characters (Chinese, Emoji, ZWJ sequences).
pub(crate) fn sanitize_im_text(input: &str) -> String {
    input
        .chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{0000}'..='\u{0008}'
                    | '\u{000B}'..='\u{000C}'
                    | '\u{000E}'..='\u{001F}'
                    | '\u{007F}'
            )
        })
        .collect()
}

pub(crate) fn sanitize_send_message_request(body: &mut SendMessageRequest) {
    for part in &mut body.parts {
        match part {
            SendPartRequest::Quote { text }
            | SendPartRequest::Text { text }
            | SendPartRequest::Post { text }
            | SendPartRequest::Markdown { text } => {
                *text = sanitize_im_text(text);
            }
            SendPartRequest::Image { .. }
            | SendPartRequest::File { .. }
            | SendPartRequest::Card { .. }
            | SendPartRequest::Progress { .. }
            | SendPartRequest::Video { .. }
            | SendPartRequest::Audio { .. }
            | SendPartRequest::NativeCard { .. } => {}
        }
    }
    if let Some(text) = &mut body.text {
        *text = sanitize_im_text(text);
    }
    if body.msg_type == "text" {
        match &mut body.content {
            serde_json::Value::String(text) => {
                *text = sanitize_im_text(text);
            }
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::String(text)) = map.get_mut("text") {
                    *text = sanitize_im_text(text);
                }
            }
            _ => {}
        }
    }
    if let Some(rich_card) = &mut body.rich_card {
        if let Some(title) = &mut rich_card.title {
            *title = sanitize_im_text(title);
        }
        if let Some(text) = &mut rich_card.text {
            *text = sanitize_im_text(text);
        }
        if let Some(image_alt) = &mut rich_card.image_alt {
            *image_alt = sanitize_im_text(image_alt);
        }
    }
    for follow_up in &mut body.follow_ups {
        *follow_up = sanitize_im_text(follow_up);
    }
}

pub(crate) async fn handle_messages_send_body(
    service: &ImGatewayService,
    mut body: SendMessageRequest,
) -> Response<BoxBody> {
    sanitize_send_message_request(&mut body);
    if !body.parts.is_empty() || body.destination.is_some() {
        return handle_message_bundle_send(service, body).await;
    }

    let resolved = match resolve_send_message_request(service, &body) {
        Ok(v) => v,
        Err((status, message)) => return error_response(status, &message),
    };

    if !resolved.provider.enabled {
        return error_response(StatusCode::BAD_REQUEST, "Provider is disabled");
    }

    if !resolved.target.enabled {
        return error_response(StatusCode::BAD_REQUEST, "Target is disabled");
    }

    let client = service.provider_client(&resolved.provider);
    if let Err(message) = validate_features(&client.channel_capabilities(&resolved.provider), &body)
    {
        return error_response(StatusCode::BAD_REQUEST, message);
    }
    let mut prepared = match prepare_outbound_content(
        &client,
        &resolved.provider,
        &body,
        resolved.content,
    )
    .await
    {
        Ok(content) => content,
        Err((status, message)) => return error_response(status, &message),
    };
    if should_redact_group_outbound_target(&resolved.provider, &resolved.target) {
        let extras: Vec<&str> = resolved
            .provider
            .secret_ref
            .as_deref()
            .into_iter()
            .collect();
        crate::im_gateway::owner_auth::redact_outbound_json_value(&mut prepared, &extras);
    }
    let content_preview = build_content_preview(&body.msg_type, &prepared);
    let log_content = (body.msg_type == "text").then(|| {
        prepared
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| serde_json::to_string(&prepared).unwrap_or_default())
    });
    let log_msg_type = outbound_log_msg_type(&resolved.provider, &body.msg_type);
    let idempotency_key = body
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if idempotency_key.is_some_and(|value| value.len() > 512) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "idempotency_key must be at most 512 bytes",
        );
    }
    let outbox_send = if let Some(key) = idempotency_key {
        use sha2::{Digest, Sha256};
        let payload = serde_json::to_vec(&prepared).unwrap_or_default();
        let payload_sha256 = format!("{:x}", Sha256::digest(payload));
        match service.outbox_store.begin(
            key,
            &resolved.provider.id,
            &resolved.log_target_id,
            &body.msg_type,
            &payload_sha256,
        ) {
            Ok(crate::im_gateway::ImOutboxBegin::Replay { message_id }) => {
                return json_response(&crate::im_gateway::types::SendResult {
                    message_id,
                    request_id: Some("idempotent-replay".to_string()),
                    thread_id: None,
                });
            }
            Ok(crate::im_gateway::ImOutboxBegin::Send { stable_client_id }) => {
                Some((key.to_string(), stable_client_id))
            }
            Err(error) => {
                return error_response(StatusCode::CONFLICT, &error.to_string());
            }
        }
    } else {
        None
    };

    // Send via the configured provider implementation.
    let result = if body.msg_type == "text" {
        let text = prepared
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| serde_json::to_string(&prepared).unwrap_or_default());
        client
            .send_intent(
                &resolved.provider,
                &resolved.target,
                &text,
                outbox_send.as_ref().map(|(_, id)| id.as_str()),
                crate::im_gateway::delivery::Intent::Proactive,
            )
            .await
    } else if body.msg_type == "image" {
        let image_key = prepared
            .get("image_key")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        client
            .send_image(&resolved.provider, &resolved.target, image_key, None)
            .await
    } else {
        client
            .send_card(
                &resolved.provider,
                &resolved.target,
                prepared.clone(),
                Default::default(),
            )
            .await
    };

    if let Some((key, _)) = outbox_send.as_ref() {
        match &result {
            Ok(send_result) => {
                if let Err(error) = service
                    .outbox_store
                    .mark_sent(key, send_result.message_id.as_deref())
                {
                    return error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        &format!(
                            "provider acknowledged the message but the durable outbox commit failed: {error}"
                        ),
                    );
                }
            }
            Err(error) => {
                if let Err(store_error) = service.outbox_store.mark_pending(key, &error.to_string())
                {
                    error!(
                        error = %store_error,
                        idempotency_key = %key,
                        "failed to return IM outbox record to pending"
                    );
                }
            }
        }
    }

    // Record outbound message log
    let (status, message_id, error_msg) = match &result {
        Ok(r) => (MessageStatus::Success, r.message_id.clone(), None),
        Err(e) => (MessageStatus::from_error(e), None, Some(e.to_string())),
    };
    let log = ImMessageLog {
        id: uuid_short(),
        provider_id: resolved.provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(resolved.target.receive_id.clone()),
        target_name: Some(resolved.log_target_name),
        message_id,
        msg_type: Some(log_msg_type),
        content: log_content,
        content_preview,
        trigger: Some("api".to_string()),
        error: error_msg,
        sender_open_id: None,
        event_id: None,
        reaction_added: None,
    };
    if let Err(e) = service.message_log_store.add(log) {
        error!(error = %e, "failed to store outbound message log");
    }

    if let Ok(send_result) = &result {
        maybe_persist_auto_thread_binding_from_send(
            service,
            &resolved.provider,
            &resolved.target,
            body.reply_to_message_id.as_deref(),
            body.reply_in_thread,
            send_result.thread_id.as_deref(),
        );
        push_send_follow_ups_best_effort(
            &client,
            &resolved.provider,
            &resolved.target,
            body.reply_in_thread,
            send_result.message_id.as_deref(),
            &body.follow_ups,
        )
        .await;
    }

    match result {
        Ok(result) => json_response(&result),
        Err(bifrost_core::BifrostError::DeliveryDeferred(reason)) => json_response_with_status(
            StatusCode::ACCEPTED,
            &serde_json::json!({"status":"deferred","reason":reason}),
        ),
        Err(e) if e.to_string().contains("not send-ready") => {
            error_response(StatusCode::CONFLICT, &e.to_string())
        }
        Err(e) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to send message: {e}"),
        ),
    }
}

fn maybe_persist_auto_thread_binding_from_send(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    target: &ImTarget,
    reply_to_message_id: Option<&str>,
    reply_in_thread: bool,
    returned_thread_id: Option<&str>,
) {
    if !reply_in_thread
        || provider.provider_type != crate::im_gateway::types::ImProviderType::Feishu
        || !provider.effective_group_reply_in_thread()
        || !target.receive_id_type.eq_ignore_ascii_case("chat_id")
    {
        return;
    }
    let (Some(root_msg_id), Some(feishu_thread_id)) = (
        reply_to_message_id.map(str::trim).filter(|v| !v.is_empty()),
        returned_thread_id.map(str::trim).filter(|v| !v.is_empty()),
    ) else {
        return;
    };
    let _ = persist_auto_thread_binding(
        &service.group_context_store,
        &provider.id,
        &target.receive_id,
        feishu_thread_id,
        root_msg_id,
        None,
        None,
        None,
        None,
        now_ms(),
    );
}

async fn push_send_follow_ups_best_effort(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    target: &ImTarget,
    reply_in_thread: bool,
    message_id: Option<&str>,
    raw_follow_ups: &[String],
) {
    if raw_follow_ups.is_empty()
        || reply_in_thread
        || provider.provider_type != crate::im_gateway::types::ImProviderType::Feishu
        || crate::im_gateway::feishu::parse_feishu_doc_comment_target(&target.receive_id).is_some()
    {
        return;
    }
    let Some(msg_id) = message_id
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.starts_with("dry-run-"))
    else {
        return;
    };
    let suggestions = manager::followups::normalize_manual_follow_ups(raw_follow_ups);
    if suggestions.is_empty() {
        return;
    }
    let Some(feishu) = client.feishu() else {
        return;
    };
    if target.receive_id_type.eq_ignore_ascii_case("chat_id") {
        if let Ok(info) = feishu.fetch_chat_info(provider, &target.receive_id).await {
            if info
                .chat_mode
                .as_deref()
                .is_some_and(|mode| !mode.eq_ignore_ascii_case("p2p"))
            {
                return;
            }
        }
    }
    if let Err(error) = feishu.push_follow_up(provider, msg_id, &suggestions).await {
        debug!(
            provider_id = %provider.id,
            message_id = msg_id,
            error = %error,
            "best-effort Feishu push_follow_up on im send failed; ignoring"
        );
    }
}

#[derive(Debug)]
pub(crate) struct UploadMessageMetadata {
    pub(crate) provider_id: String,
    pub(crate) kind: String,
    pub(crate) file_name: String,
    pub(crate) mime_type: Option<String>,
    pub(crate) image_type: String,
}

#[derive(Debug)]
pub(crate) struct UploadMessageRequest {
    pub(crate) metadata: UploadMessageMetadata,
    pub(crate) body: Vec<u8>,
}

pub(super) async fn handle_messages_upload(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    handle_messages_upload_with_delegation(req, service, true).await
}

#[cfg(test)]
pub(super) async fn handle_messages_upload_in_process(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    handle_messages_upload_with_delegation(req, service, false).await
}

async fn handle_messages_upload_with_delegation(
    req: Request<Incoming>,
    service: &ImGatewayService,
    delegate_to_worker: bool,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }

    let query = req.uri().query().unwrap_or_default();
    let params: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let required = |name: &str| {
        params
            .get(name)
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("query parameter '{name}' is required"))
    };
    let provider_id = match required("provider_id") {
        Ok(value) => value,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
    };
    let kind = match required("kind") {
        Ok("image") => "image",
        Ok("file") => "file",
        Ok(other) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("unsupported upload kind '{other}'; supported: image, file"),
            )
        }
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
    };
    let file_name =
        match required("file_name") {
            Ok(value) if is_safe_upload_file_name(value) => value,
            Ok(_) => return error_response(
                StatusCode::BAD_REQUEST,
                "file_name must be a plain file name without path components or control characters",
            ),
            Err(message) => return error_response(StatusCode::BAD_REQUEST, &message),
        };

    let Some(provider) = service.provider_store.get(provider_id) else {
        return error_response(StatusCode::NOT_FOUND, "Provider not found");
    };
    if !provider.enabled {
        return error_response(StatusCode::BAD_REQUEST, "Provider is disabled");
    }
    let client = service.provider_client(&provider);
    let capabilities = client.send_capabilities(&provider);
    let Some(capability) = capabilities.part(kind) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("provider '{provider_id}' does not support {kind} uploads"),
        );
    };
    if capability.support == crate::im_gateway::types::ImSendSupportLevel::Unsupported {
        return error_response(
            StatusCode::BAD_REQUEST,
            capability
                .reason
                .as_deref()
                .unwrap_or("upload type is unsupported by this provider"),
        );
    }
    let max_bytes = capability.max_bytes.unwrap_or(10 * 1024 * 1024);
    if req
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > max_bytes)
    {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!("{kind} upload exceeds the {max_bytes} byte limit"),
        );
    }
    let mime_type = params
        .get("mime_type")
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            req.headers()
                .get(hyper::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        });
    let metadata = UploadMessageMetadata {
        provider_id: provider_id.to_string(),
        kind: kind.to_string(),
        file_name: file_name.to_string(),
        mime_type,
        image_type: params
            .get("image_type")
            .cloned()
            .unwrap_or_else(|| "message".to_string()),
    };
    if delegate_to_worker
        && crate::worker_runtime::worker_execution_enabled(
            crate::worker_runtime::WorkerKind::ImGateway,
        )
        && !crate::worker_runtime::im_gateway::is_im_gateway_worker_process()
    {
        return crate::worker_runtime::im_gateway::upload_message_stream(
            metadata,
            req.into_body(),
            max_bytes,
        )
        .await;
    }

    let body = match http_body_util::Limited::new(req.into_body(), max_bytes as usize)
        .collect()
        .await
    {
        Ok(body) => body.to_bytes(),
        Err(error) => {
            return error_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!("{kind} upload exceeded the {max_bytes} byte streaming limit: {error}"),
            )
        }
    };
    if body.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "upload body must not be empty");
    }
    if body.len() as u64 > max_bytes {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!("{kind} upload exceeds the {max_bytes} byte limit"),
        );
    }

    let upload = UploadMessageRequest {
        metadata,
        body: body.to_vec(),
    };
    handle_messages_upload_body(service, upload).await
}

pub(crate) async fn handle_messages_upload_body(
    service: &ImGatewayService,
    upload: UploadMessageRequest,
) -> Response<BoxBody> {
    let metadata = upload.metadata;
    let Some(provider) = service.provider_store.get(&metadata.provider_id) else {
        return error_response(StatusCode::NOT_FOUND, "Provider not found");
    };
    if !provider.enabled {
        return error_response(StatusCode::BAD_REQUEST, "Provider is disabled");
    }
    let client = service.provider_client(&provider);
    let capabilities = client.send_capabilities(&provider);
    let Some(capability) = capabilities.part(&metadata.kind) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!(
                "provider '{}' does not support {} uploads",
                metadata.provider_id, metadata.kind
            ),
        );
    };
    if capability.support == crate::im_gateway::types::ImSendSupportLevel::Unsupported {
        return error_response(
            StatusCode::BAD_REQUEST,
            capability
                .reason
                .as_deref()
                .unwrap_or("upload type is unsupported by this provider"),
        );
    }
    let max_bytes = capability.max_bytes.unwrap_or(10 * 1024 * 1024);
    if upload.body.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "upload body must not be empty");
    }
    if upload.body.len() as u64 > max_bytes {
        return error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!(
                "{} upload exceeds the {max_bytes} byte limit",
                metadata.kind
            ),
        );
    }

    let result = if metadata.kind == "image" {
        client
            .upload_image(
                &provider,
                &metadata.image_type,
                &metadata.file_name,
                upload.body,
                metadata.mime_type.as_deref(),
            )
            .await
            .map(|uploaded| {
                serde_json::json!({
                    "kind": "image",
                    "key": uploaded.image_key,
                    "request_id": uploaded.request_id,
                })
            })
    } else {
        client
            .upload_file(
                &provider,
                &metadata.file_name,
                upload.body,
                metadata.mime_type.as_deref(),
            )
            .await
            .map(|file_key| serde_json::json!({ "kind": "file", "key": file_key }))
    };

    match result {
        Ok(value) => json_response(&value),
        Err(error) => error_response(
            StatusCode::BAD_GATEWAY,
            &format!("failed to upload {}: {error}", metadata.kind),
        ),
    }
}

fn is_safe_upload_file_name(file_name: &str) -> bool {
    !file_name.is_empty()
        && !file_name.chars().any(char::is_control)
        && !file_name.contains('/')
        && !file_name.contains('\\')
        && Path::new(file_name)
            .file_name()
            .and_then(|value| value.to_str())
            == Some(file_name)
}

pub(super) async fn handle_message_bundle_send(
    service: &ImGatewayService,
    body: SendMessageRequest,
) -> Response<BoxBody> {
    if body.parts.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "parts must not be empty");
    }
    if body.parts.len() > 16 {
        return error_response(
            StatusCode::BAD_REQUEST,
            "parts must contain at most 16 items",
        );
    }
    for (index, part) in body.parts.iter().enumerate() {
        if let Err(message) = validate_send_part(part) {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("invalid part at index {index}: {message}"),
            );
        }
    }
    let provider_id = match body
        .provider_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => value,
        None => return error_response(StatusCode::BAD_REQUEST, "provider_id is required"),
    };
    let Some(provider) = service.provider_store.get(provider_id) else {
        return error_response(StatusCode::NOT_FOUND, "Provider not found");
    };
    if !provider.enabled {
        return error_response(StatusCode::BAD_REQUEST, "Provider is disabled");
    }
    let (target, log_target_id, log_target_name, destination) =
        match resolve_bundle_destination(service, &provider, &body) {
            Ok(value) => value,
            Err((status, message)) => return error_response(status, &message),
        };
    if !target.enabled {
        return error_response(StatusCode::BAD_REQUEST, "Target is disabled");
    }
    let idempotency_key = body
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if idempotency_key.is_some_and(|value| value.len() > 480) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "bundle idempotency_key must be at most 480 bytes",
        );
    }

    let client = service.provider_client(&provider);
    let channel = client.channel_capabilities(&provider);
    if let Err(message) = validate_features(&channel, &body) {
        return error_response(StatusCode::BAD_REQUEST, message);
    }
    let capabilities = channel.send;
    let bundle_id = idempotency_key
        .map(str::to_string)
        .unwrap_or_else(|| format!("im-bundle-{}", uuid_short()));
    let mut receipts = Vec::with_capacity(body.parts.len());

    for (index, part) in body.parts.iter().enumerate() {
        let requested_kind = part.kind();
        let capability = capabilities.part(requested_kind);
        let mut delivered_kind = capability
            .and_then(|value| value.delivered_as.as_deref())
            .unwrap_or(requested_kind)
            .to_string();
        let mut warning = capability.and_then(|value| {
            (value.support == crate::im_gateway::types::ImSendSupportLevel::Degraded)
                .then(|| value.reason.clone())
                .flatten()
        });
        if capability.is_none_or(|value| {
            value.support == crate::im_gateway::types::ImSendSupportLevel::Unsupported
        }) {
            let error = capability
                .and_then(|value| value.reason.clone())
                .unwrap_or_else(|| format!("{requested_kind} is unsupported by this provider"));
            receipts.push(SendPartReceipt {
                index,
                requested_kind: requested_kind.to_string(),
                delivered_kind,
                status: "failed".to_string(),
                message_id: None,
                request_id: None,
                thread_id: None,
                warning: None,
                error: Some(error),
            });
            continue;
        }

        if let (
            Some(wx),
            SendPartRequest::File { file_key, .. }
            | SendPartRequest::Video { file_key }
            | SendPartRequest::Audio { file_key },
        ) = (client.weixin(), part)
        {
            if let Some(actual) = wx.media_kind(&provider, file_key) {
                if actual != delivered_kind && (requested_kind != "file" || actual == "image") {
                    warning = Some(format!(
                        "uploaded content is {actual}, requested {requested_kind}"
                    ));
                }
                delivered_kind = actual.to_owned();
            }
        }
        if body.require_native && warning.is_some() {
            receipts.push(SendPartReceipt {
                index,
                requested_kind: requested_kind.to_owned(),
                delivered_kind,
                status: "failed".into(),
                message_id: None,
                request_id: None,
                thread_id: None,
                warning: None,
                error: Some("native delivery required; conversion refused".into()),
            });
            continue;
        }

        let normalized_reply_to = body
            .reply_to_message_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty());
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(serde_json::to_vec(part).unwrap_or_default());
        if let Some(reply_to) = normalized_reply_to {
            hasher.update(b"\x1freply_to:");
            hasher.update(reply_to.as_bytes());
        }
        if body.reply_in_thread {
            hasher.update(b"\x1freply_in_thread:1");
        }
        let payload_sha256 = format!("{:x}", hasher.finalize());
        let part_key = idempotency_key.map(|key| format!("{key}:{index:03}"));
        let stable_client_id = if let Some(key) = part_key.as_deref() {
            match service.outbox_store.begin(
                key,
                &provider.id,
                &log_target_id,
                requested_kind,
                &payload_sha256,
            ) {
                Ok(crate::im_gateway::ImOutboxBegin::Replay { message_id }) => {
                    receipts.push(SendPartReceipt {
                        index,
                        requested_kind: requested_kind.to_string(),
                        delivered_kind,
                        status: "success".to_string(),
                        message_id,
                        request_id: Some("idempotent-replay".to_string()),
                        thread_id: None,
                        warning,
                        error: None,
                    });
                    continue;
                }
                Ok(crate::im_gateway::ImOutboxBegin::Send { stable_client_id }) => {
                    Some(stable_client_id)
                }
                Err(error) => {
                    receipts.push(SendPartReceipt {
                        index,
                        requested_kind: requested_kind.to_string(),
                        delivered_kind,
                        status: "failed".to_string(),
                        message_id: None,
                        request_id: None,
                        thread_id: None,
                        warning,
                        error: Some(error.to_string()),
                    });
                    continue;
                }
            }
        } else {
            None
        };

        let send_result = send_bundle_part(
            &client,
            &provider,
            &target,
            part,
            stable_client_id.as_deref(),
            normalized_reply_to,
            body.reply_in_thread,
        )
        .await;
        let (status, message_id, request_id, thread_id, error) = match send_result {
            Ok(result) => {
                maybe_persist_auto_thread_binding_from_send(
                    service,
                    &provider,
                    &target,
                    normalized_reply_to,
                    body.reply_in_thread,
                    result.thread_id.as_deref(),
                );
                if let Some(key) = part_key.as_deref() {
                    if let Err(error) = service
                        .outbox_store
                        .mark_sent(key, result.message_id.as_deref())
                    {
                        receipts.push(SendPartReceipt {
                            index,
                            requested_kind: requested_kind.to_string(),
                            delivered_kind,
                            status: "failed".to_string(),
                            message_id: result.message_id,
                            request_id: result.request_id,
                            thread_id: result.thread_id,
                            warning,
                            error: Some(format!(
                                "provider acknowledged the part but outbox commit failed: {error}"
                            )),
                        });
                        continue;
                    }
                }
                (
                    "success",
                    result.message_id,
                    result.request_id,
                    result.thread_id,
                    None,
                )
            }
            Err(error) => {
                if let Some(key) = part_key.as_deref() {
                    let _ = service.outbox_store.mark_pending(key, &error.to_string());
                }
                (
                    if matches!(error, bifrost_core::BifrostError::DeliveryDeferred(_)) {
                        "deferred"
                    } else {
                        "failed"
                    },
                    None,
                    None,
                    None,
                    Some(error.to_string()),
                )
            }
        };

        let preview = bundle_part_preview(part);
        let log = ImMessageLog {
            id: uuid_short(),
            provider_id: provider.id.clone(),
            direction: MessageDirection::Outbound,
            status: if status == "deferred" {
                MessageStatus::Deferred
            } else if status == "success" {
                MessageStatus::Success
            } else {
                MessageStatus::Failed
            },
            timestamp: now_ms(),
            target_id: Some(target.receive_id.clone()),
            target_name: Some(log_target_name.clone()),
            message_id: message_id.clone(),
            msg_type: Some(delivered_kind.clone()),
            content: matches!(
                part,
                SendPartRequest::Text { .. } | SendPartRequest::Post { .. }
            )
            .then(|| preview.clone()),
            content_preview: Some(preview),
            trigger: Some(format!("api:{bundle_id}")),
            error: error.clone(),
            sender_open_id: None,
            event_id: None,
            reaction_added: None,
        };
        if let Err(log_error) = service.message_log_store.add(log) {
            error!(error = %log_error, "failed to store outbound bundle part log");
        }
        receipts.push(SendPartReceipt {
            index,
            requested_kind: requested_kind.to_string(),
            delivered_kind,
            status: status.to_string(),
            message_id,
            request_id,
            thread_id,
            warning,
            error,
        });
    }

    let last_success_message_id = receipts
        .iter()
        .rev()
        .find(|receipt| receipt.status == "success")
        .and_then(|receipt| receipt.message_id.as_deref());
    push_send_follow_ups_best_effort(
        &client,
        &provider,
        &target,
        body.reply_in_thread,
        last_success_message_id,
        &body.follow_ups,
    )
    .await;

    let success_count = receipts
        .iter()
        .filter(|receipt| receipt.status == "success")
        .count();
    let status = if success_count == receipts.len() {
        "success"
    } else if receipts.iter().all(|r| r.status == "deferred") {
        "deferred"
    } else if success_count == 0 {
        "failed"
    } else {
        "partial_success"
    };
    let response = SendBundleResponse {
        bundle_id,
        provider_id: provider.id,
        destination,
        status: status.to_string(),
        receipts,
    };
    let http_status = match status {
        "success" => StatusCode::OK,
        "deferred" => StatusCode::ACCEPTED,
        "partial_success" => StatusCode::MULTI_STATUS,
        _ => StatusCode::BAD_GATEWAY,
    };
    json_response_with_status(http_status, &response)
}

fn validate_features(
    caps: &crate::im_gateway::types::ImChannelCapabilities,
    body: &SendMessageRequest,
) -> Result<(), &'static str> {
    if body.reply_in_thread
        && (!caps.conversation.thread
            || body
                .reply_to_message_id
                .as_deref()
                .is_none_or(|s| s.trim().is_empty()))
    {
        return Err("thread reply requires a supported channel and message ID");
    }
    if body.reply_to_message_id.is_some() && !caps.interaction.native_reply {
        return Err("native replies unsupported; use quote for a readable excerpt");
    }
    if !body.follow_ups.is_empty() && caps.compact() {
        return Err("follow-up buttons unsupported");
    }
    if body.require_native
        && body.parts.is_empty()
        && !matches!(body.msg_type.as_str(), "text" | "image")
        && caps.compact()
    {
        return Err("native cards unsupported");
    }
    Ok(())
}

fn valid_progress_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
}

pub(super) fn validate_send_part(part: &SendPartRequest) -> std::result::Result<(), String> {
    match part {
        SendPartRequest::Progress {
            task_id,
            run_id,
            tool_id,
            tool_name,
            state,
        } => {
            if !valid_progress_id(task_id)
                || !valid_progress_id(run_id)
                || tool_id.as_ref().is_some_and(|v| !valid_progress_id(v))
                || tool_name.as_ref().is_some_and(|v| !valid_progress_id(v))
                || tool_id.is_some() != tool_name.is_some()
                || !((tool_id.is_some()
                    && matches!(state.as_str(), "start" | "success" | "failed" | "cancelled"))
                    || (tool_id.is_none()
                        && matches!(state.as_str(), "running" | "waiting" | "checking")))
            {
                return Err("invalid progress identifiers, tool pair or state".into());
            }
        }
        SendPartRequest::Video { file_key } | SendPartRequest::Audio { file_key } => {
            if file_key.trim().is_empty() {
                return Err("file_key must not be empty".into());
            }
        }
        SendPartRequest::Quote { text }
        | SendPartRequest::Text { text }
        | SendPartRequest::Post { text }
        | SendPartRequest::Markdown { text } => {
            if text.trim().is_empty() {
                return Err("text must not be empty".to_string());
            }
        }
        SendPartRequest::Image { image_key } => {
            if image_key.trim().is_empty() {
                return Err("image_key must not be empty".to_string());
            }
        }
        SendPartRequest::File {
            file_key,
            file_name,
        } => {
            if file_key.trim().is_empty() {
                return Err("file_key must not be empty".to_string());
            }
            if file_name
                .as_deref()
                .is_some_and(|name| !is_safe_upload_file_name(name))
            {
                return Err("file_name must be a plain file name".to_string());
            }
        }
        SendPartRequest::Card { card } | SendPartRequest::NativeCard { card } => {
            if !card.is_object() {
                return Err("card must be a JSON object".to_string());
            }
        }
    }
    Ok(())
}

pub(super) fn resolve_bundle_destination(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    body: &SendMessageRequest,
) -> std::result::Result<(ImTarget, String, String, String), (StatusCode, String)> {
    let destination = body.destination.clone().unwrap_or_else(|| {
        body.target_id
            .as_deref()
            .filter(|value| !matches!(*value, "__owner__" | "owner"))
            .map(|target_id| SendDestinationRequest::Target {
                target_id: target_id.to_string(),
            })
            .unwrap_or(SendDestinationRequest::Owner)
    });
    match destination {
        SendDestinationRequest::Owner => {
            let owner = provider
                .owner_open_id
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .ok_or_else(|| {
                    (
                        StatusCode::BAD_REQUEST,
                        format!("Provider '{}' has no owner_open_id", provider.id),
                    )
                })?;
            Ok((
                ImTarget {
                    id: "__owner__".to_string(),
                    provider_id: provider.id.clone(),
                    display_name: "Owner".to_string(),
                    receive_id_type: "open_id".to_string(),
                    receive_id: owner,
                    default_msg_type: "text".to_string(),
                    enabled: true,
                    created_at: 0,
                    updated_at: 0,
                },
                "__owner__".to_string(),
                "Owner".to_string(),
                "owner".to_string(),
            ))
        }
        SendDestinationRequest::Target { target_id } => {
            let target = service.target_store.get(&target_id).ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    format!("Target '{target_id}' not found"),
                )
            })?;
            if target.provider_id != provider.id {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "Target '{target_id}' does not belong to provider '{}'",
                        provider.id
                    ),
                ));
            }
            let display_name = target.display_name.clone();
            Ok((
                target,
                target_id.clone(),
                display_name,
                format!("target:{target_id}"),
            ))
        }
        SendDestinationRequest::Direct {
            receive_id_type,
            receive_id,
        } => {
            let receive_id_type = receive_id_type.trim().to_string();
            let capabilities = service
                .provider_client(provider)
                .send_capabilities(provider);
            if !capabilities
                .receive_id_types
                .iter()
                .any(|value| value == &receive_id_type)
            {
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!(
                        "receive_id_type '{}' is not supported by provider '{}'; supported: {}",
                        receive_id_type,
                        provider.id,
                        capabilities.receive_id_types.join(", ")
                    ),
                ));
            }
            let receive_id = receive_id.trim();
            if receive_id.is_empty() {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "receive_id must not be empty".to_string(),
                ));
            }
            let masked = if receive_id.chars().count() > 8 {
                format!("{}***", receive_id.chars().take(8).collect::<String>())
            } else {
                receive_id.to_string()
            };
            let summary = format!("direct:{receive_id_type}:{masked}");
            Ok((
                ImTarget {
                    id: summary.clone(),
                    provider_id: provider.id.clone(),
                    display_name: "Direct recipient".to_string(),
                    receive_id_type,
                    receive_id: receive_id.to_string(),
                    default_msg_type: "text".to_string(),
                    enabled: true,
                    created_at: 0,
                    updated_at: 0,
                },
                summary.clone(),
                "Direct recipient".to_string(),
                summary,
            ))
        }
    }
}

pub(super) fn should_redact_group_outbound_target(
    provider: &ImProviderConfig,
    target: &ImTarget,
) -> bool {
    provider.provider_type == crate::im_gateway::types::ImProviderType::Feishu
        && provider.owner_auth_enabled
        && (target.receive_id_type.eq_ignore_ascii_case("chat_id")
            || crate::im_gateway::feishu::parse_feishu_doc_comment_target(&target.receive_id)
                .is_some())
}

pub(super) fn maybe_redact_bundle_part<'a>(
    provider: &ImProviderConfig,
    target: &ImTarget,
    part: &'a SendPartRequest,
) -> std::borrow::Cow<'a, SendPartRequest> {
    if !should_redact_group_outbound_target(provider, target) {
        return std::borrow::Cow::Borrowed(part);
    }
    let extras: Vec<&str> = provider.secret_ref.as_deref().into_iter().collect();
    match part {
        SendPartRequest::Text { text } => std::borrow::Cow::Owned(SendPartRequest::Text {
            text: crate::im_gateway::owner_auth::redact_outbound_credentials(text, &extras)
                .into_owned(),
        }),
        SendPartRequest::Post { text } => std::borrow::Cow::Owned(SendPartRequest::Post {
            text: crate::im_gateway::owner_auth::redact_outbound_credentials(text, &extras)
                .into_owned(),
        }),
        SendPartRequest::Markdown { text } => std::borrow::Cow::Owned(SendPartRequest::Markdown {
            text: crate::im_gateway::owner_auth::redact_outbound_credentials(text, &extras)
                .into_owned(),
        }),
        SendPartRequest::NativeCard { card } => {
            let mut cloned = card.clone();
            crate::im_gateway::owner_auth::redact_outbound_json_value(&mut cloned, &extras);
            std::borrow::Cow::Owned(SendPartRequest::NativeCard { card: cloned })
        }
        SendPartRequest::Card { .. }
        | SendPartRequest::Progress { .. }
        | SendPartRequest::Quote { .. }
        | SendPartRequest::Audio { .. }
        | SendPartRequest::Video { .. }
        | SendPartRequest::Image { .. }
        | SendPartRequest::File { .. } => std::borrow::Cow::Borrowed(part),
    }
}

async fn send_bundle_part(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    target: &ImTarget,
    part: &SendPartRequest,
    stable_client_id: Option<&str>,
    reply_to_message_id: Option<&str>,
    reply_in_thread: bool,
) -> bifrost_core::Result<crate::im_gateway::types::SendResult> {
    let converted;
    let part = match part {
        SendPartRequest::Video { file_key } | SendPartRequest::Audio { file_key } => {
            converted = SendPartRequest::File {
                file_key: file_key.clone(),
                file_name: None,
            };
            &converted
        }
        SendPartRequest::Quote { text } => {
            converted = SendPartRequest::Text {
                text: format!("引用：{}", text.trim()),
            };
            &converted
        }
        SendPartRequest::Card { card } => {
            converted = if client
                .send_capabilities(provider)
                .part("card")
                .is_none_or(|cap| {
                    cap.support != crate::im_gateway::types::ImSendSupportLevel::Native
                }) {
                SendPartRequest::Text {
                    text: sanitize_im_text(&readable_card(card)),
                }
            } else {
                SendPartRequest::NativeCard { card: card.clone() }
            };
            &converted
        }
        SendPartRequest::Progress {
            task_id,
            run_id,
            tool_id,
            tool_name,
            state,
        } => {
            let run = format!("{}-{task_id}-{run_id}", task_id.len());
            if let (Some(wx), Some(tool_id), Some(tool_name)) =
                (client.weixin(), tool_id, tool_name)
            {
                let id = format!(
                    "progress-{}",
                    blake3::hash(format!("{run}/{tool_id}/{state}").as_bytes()).to_hex()
                );
                return wx
                    .send_tool_progress(
                        provider,
                        target,
                        crate::im_gateway::weixin::WeixinToolProgress {
                            channel_run_id: &run,
                            client_msg_id: &id,
                            tool_name,
                            tool_call_id: Some(tool_id),
                            finished_status: match state.as_str() {
                                "start" => None,
                                "success" => Some("success"),
                                _ => Some("failed"),
                            },
                        },
                    )
                    .await;
            }
            let summary = format!(
                "{task_id} · {run_id} · {} {state}",
                tool_id.as_deref().unwrap_or_default()
            );
            if client.feishu().is_none() || reply_to_message_id.is_none() {
                return client
                    .send_intent(
                        provider,
                        target,
                        &summary,
                        stable_client_id,
                        crate::im_gateway::delivery::Intent::Summary,
                    )
                    .await;
            }
            converted = SendPartRequest::Text { text: summary };
            &converted
        }
        _ => part,
    };
    let redacted_part = maybe_redact_bundle_part(provider, target, part);
    let part: &SendPartRequest = redacted_part.as_ref();
    if provider.provider_type == crate::im_gateway::types::ImProviderType::Feishu
        && crate::im_gateway::feishu::parse_feishu_doc_comment_target(&target.receive_id).is_none()
    {
        if let (Some(feishu), Some(reply_msg_id)) = (client.feishu(), reply_to_message_id) {
            return match part {
                SendPartRequest::Card { .. }
                | SendPartRequest::Video { .. }
                | SendPartRequest::Audio { .. }
                | SendPartRequest::Quote { .. }
                | SendPartRequest::Progress { .. } => unreachable!("normalized part"),
                SendPartRequest::Post { text } => {
                    feishu
                        .reply_post_markdown(
                            provider,
                            reply_msg_id,
                            text,
                            reply_in_thread,
                            stable_client_id,
                        )
                        .await
                }
                SendPartRequest::Text { text } | SendPartRequest::Markdown { text } => {
                    let card = crate::im_gateway::feishu::build_default_text_card(text);
                    if reply_in_thread {
                        feishu
                            .reply_card_preserving_header_in_thread(
                                provider,
                                reply_msg_id,
                                card,
                                stable_client_id,
                            )
                            .await
                    } else {
                        feishu
                            .reply_card_preserving_header(
                                provider,
                                reply_msg_id,
                                card,
                                stable_client_id,
                            )
                            .await
                    }
                }
                SendPartRequest::Image { image_key } => {
                    feishu
                        .reply_image(
                            provider,
                            reply_msg_id,
                            image_key,
                            reply_in_thread,
                            stable_client_id,
                        )
                        .await
                }
                SendPartRequest::File { file_key, .. } => {
                    feishu
                        .reply_file(
                            provider,
                            reply_msg_id,
                            file_key,
                            reply_in_thread,
                            stable_client_id,
                        )
                        .await
                }
                SendPartRequest::NativeCard { card } => {
                    if reply_in_thread {
                        feishu
                            .reply_card_preserving_header_in_thread(
                                provider,
                                reply_msg_id,
                                card.clone(),
                                stable_client_id,
                            )
                            .await
                    } else {
                        feishu
                            .reply_card_preserving_header(
                                provider,
                                reply_msg_id,
                                card.clone(),
                                stable_client_id,
                            )
                            .await
                    }
                }
            };
        }
    }
    match part {
        SendPartRequest::Card { .. }
        | SendPartRequest::Video { .. }
        | SendPartRequest::Audio { .. }
        | SendPartRequest::Quote { .. }
        | SendPartRequest::Progress { .. } => unreachable!("normalized part"),
        SendPartRequest::Post { text } => {
            if provider.provider_type == crate::im_gateway::types::ImProviderType::Feishu {
                if let Some(feishu) = client.feishu() {
                    return feishu
                        .send_post_markdown(provider, target, text, stable_client_id)
                        .await;
                }
            }
            client
                .send_text_with_uuid(provider, target, text, stable_client_id)
                .await
        }
        SendPartRequest::Text { text } | SendPartRequest::Markdown { text } => {
            client
                .send_text_with_uuid(provider, target, text, stable_client_id)
                .await
        }
        SendPartRequest::Image { image_key } => {
            client
                .send_image(provider, target, image_key, stable_client_id)
                .await
        }
        SendPartRequest::File { file_key, .. } => {
            client
                .send_file(provider, target, file_key, stable_client_id)
                .await
        }
        SendPartRequest::NativeCard { card } => {
            client
                .send_native_card(
                    provider,
                    target,
                    card.clone(),
                    crate::im_gateway::types::SendOptions {
                        uuid: stable_client_id.map(str::to_string),
                        msg_type: "interactive".to_string(),
                    },
                )
                .await
        }
    }
}

fn readable_card(card: &serde_json::Value) -> String {
    fn visible(value: &serde_json::Value, output: &mut Vec<String>) {
        match value {
            serde_json::Value::Array(items) => {
                for item in items {
                    visible(item, output)
                }
            }
            serde_json::Value::Object(map) => {
                // Only render cells declared by visible columns. Rows and
                // button values may also carry hidden callback data.
                if map.get("tag").and_then(|v| v.as_str()) == Some("table") {
                    if let (Some(columns), Some(rows)) = (
                        map.get("columns").and_then(|v| v.as_array()),
                        map.get("rows").and_then(|v| v.as_array()),
                    ) {
                        for row in rows {
                            let mut fields = Vec::new();
                            for column in columns {
                                let Some(name) = column["name"].as_str() else {
                                    continue;
                                };
                                let Some(cell) = row.get(name) else { continue };
                                let mut values = vec![];
                                if cell.is_number() || cell.is_boolean() {
                                    values.push(cell.to_string());
                                } else {
                                    visible(cell, &mut values);
                                }
                                if !values.is_empty() {
                                    let title = column["display_name"].as_str().unwrap_or(name);
                                    fields.push(format!("{title}：{}", values.join(" ")));
                                }
                            }
                            if !fields.is_empty() {
                                output.push(fields.join(" | "));
                            }
                        }
                    }
                    return;
                }
                for key in [
                    "header", "title", "body", "elements", "fields", "columns", "content", "text",
                    "alt", "actions", "options", "label", "url",
                ] {
                    if let Some(child) = map.get(key) {
                        visible(child, output);
                    }
                }
            }
            serde_json::Value::String(s) if !s.trim().is_empty() => {
                output.push(s.trim().to_string())
            }
            _ => {}
        }
    }
    let mut lines = vec![];
    visible(card, &mut lines);
    lines.join("\n")
}

fn bundle_part_preview(part: &SendPartRequest) -> String {
    match part {
        SendPartRequest::Card { card } => truncate_str(&readable_card(card), 200),
        SendPartRequest::Progress { task_id, state, .. } => format!("[progress {task_id} {state}]"),
        SendPartRequest::Video { .. } => "[video]".into(),
        SendPartRequest::Audio { .. } => "[audio file]".into(),
        SendPartRequest::Quote { text } => truncate_str(text, 200),
        SendPartRequest::Text { text }
        | SendPartRequest::Post { text }
        | SendPartRequest::Markdown { text } => truncate_str(text, 200),
        SendPartRequest::Image { .. } => "[image]".to_string(),
        SendPartRequest::File { file_name, .. } => file_name
            .as_deref()
            .map(|name| format!("[file:{name}]"))
            .unwrap_or_else(|| "[file]".to_string()),
        SendPartRequest::NativeCard { card } => card
            .get("header")
            .and_then(|header| header.get("title"))
            .and_then(|title| title.get("content"))
            .and_then(|content| content.as_str())
            .map(|title| truncate_str(title, 200))
            .unwrap_or_else(|| "[native_card]".to_string()),
    }
}

#[derive(Debug)]
pub(super) struct ResolvedSendMessage {
    pub(super) provider: ImProviderConfig,
    pub(super) target: ImTarget,
    pub(super) log_target_id: String,
    pub(super) log_target_name: String,
    pub(super) content: serde_json::Value,
}

pub(super) fn resolve_send_message_request(
    service: &ImGatewayService,
    body: &SendMessageRequest,
) -> std::result::Result<ResolvedSendMessage, (StatusCode, String)> {
    let content = normalized_send_content(body)?;
    let target_id = body.target_id.as_deref().unwrap_or("__owner__");

    if matches!(target_id, "__owner__" | "owner") {
        let provider_id = body.provider_id.as_deref().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "provider_id is required when sending to owner".to_string(),
            )
        })?;
        let provider = service.provider_store.get(provider_id).ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                format!("Provider '{provider_id}' not found"),
            )
        })?;
        let owner_open_id = provider
            .owner_open_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    format!("Provider '{provider_id}' has no owner_open_id"),
                )
            })?;
        let target = ImTarget {
            id: "__owner__".to_string(),
            provider_id: provider.id.clone(),
            display_name: "Owner".to_string(),
            receive_id_type: "open_id".to_string(),
            receive_id: owner_open_id,
            default_msg_type: default_msg_type(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        };
        return Ok(ResolvedSendMessage {
            provider,
            target,
            log_target_id: "__owner__".to_string(),
            log_target_name: "Owner".to_string(),
            content,
        });
    }

    let target = service.target_store.get(target_id).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("Target '{target_id}' not found"),
        )
    })?;
    if let Some(provider_id) = body.provider_id.as_deref() {
        if target.provider_id != provider_id {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Target '{target_id}' does not belong to provider '{provider_id}'"),
            ));
        }
    }
    let provider = service
        .provider_store
        .get(&target.provider_id)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "Provider not found for target".to_string(),
            )
        })?;
    let log_target_id = target.id.clone();
    let log_target_name = target.display_name.clone();
    Ok(ResolvedSendMessage {
        provider,
        target,
        log_target_id,
        log_target_name,
        content,
    })
}

pub(super) fn normalized_send_content(
    body: &SendMessageRequest,
) -> std::result::Result<serde_json::Value, (StatusCode, String)> {
    if !body.content.is_null() {
        return Ok(body.content.clone());
    }
    if let Some(text) = &body.text {
        return Ok(serde_json::Value::String(text.clone()));
    }
    if let Some(card) = &body.card {
        return Ok(card.clone());
    }
    if let Some(image) = &body.image {
        return serde_json::to_value(image).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid image payload: {e}"),
            )
        });
    }
    if let Some(rich_card) = &body.rich_card {
        return serde_json::to_value(rich_card).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid rich_card payload: {e}"),
            )
        });
    }
    Err((
        StatusCode::BAD_REQUEST,
        "content is required for messages/send".to_string(),
    ))
}

pub(super) async fn prepare_outbound_content(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    body: &SendMessageRequest,
    content: serde_json::Value,
) -> std::result::Result<serde_json::Value, (StatusCode, String)> {
    match body.msg_type.as_str() {
        "image" => {
            let image = body.image.clone().or_else(|| parse_image_content(&content));
            let image_key = resolve_image_key(client, provider, image.as_ref()).await?;
            Ok(serde_json::json!({ "image_key": image_key }))
        }
        "interactive" => {
            if let Some(rich_card) = &body.rich_card {
                build_rich_card_content(client, provider, rich_card).await
            } else {
                Ok(content)
            }
        }
        "text" => Ok(content),
        other => Err((
            StatusCode::BAD_REQUEST,
            format!("unsupported msg_type '{other}'; supported: text, image, interactive"),
        )),
    }
}

pub(super) fn parse_image_content(content: &serde_json::Value) -> Option<SendImageRequest> {
    if content.is_null() {
        return None;
    }
    if let Some(image_key) = content.as_str().filter(|value| !value.trim().is_empty()) {
        return Some(SendImageRequest {
            image_key: Some(image_key.to_string()),
            data_base64: None,
            file_name: None,
            mime_type: None,
            image_type: default_feishu_image_type(),
        });
    }
    serde_json::from_value(content.clone()).ok()
}

pub(super) async fn resolve_image_key(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    image: Option<&SendImageRequest>,
) -> std::result::Result<String, (StatusCode, String)> {
    let image = image.ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "image payload is required for msg_type=image".to_string(),
        )
    })?;

    if let Some(image_key) = image
        .image_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(image_key.to_string());
    }

    let data_base64 = image.data_base64.as_deref().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            "image_key or data_base64 is required for image payload".to_string(),
        )
    })?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64)
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                format!("invalid image data_base64: {e}"),
            )
        })?;
    if bytes.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "image data_base64 decoded to empty bytes".to_string(),
        ));
    }

    let file_name = image.file_name.as_deref().unwrap_or("bifrost-image");
    let uploaded = client
        .upload_image(
            provider,
            &image.image_type,
            file_name,
            bytes,
            image.mime_type.as_deref(),
        )
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("failed to upload image: {e}"),
            )
        })?;
    Ok(uploaded.image_key)
}

pub(super) async fn build_rich_card_content(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    rich_card: &SendRichCardRequest,
) -> std::result::Result<serde_json::Value, (StatusCode, String)> {
    let title = rich_card
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Bifrost");
    let text = rich_card
        .text
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let image_key = if let Some(image_key) = rich_card
        .image_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(image_key.to_string())
    } else if rich_card.image.is_some() {
        Some(resolve_image_key(client, provider, rich_card.image.as_ref()).await?)
    } else {
        None
    };

    if text.is_none() && image_key.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "rich_card requires text, image_key, or image data".to_string(),
        ));
    }

    let mut elements = Vec::new();
    if let Some(image_key) = image_key {
        let alt = rich_card
            .image_alt
            .as_deref()
            .unwrap_or(title)
            .trim()
            .to_string();
        elements.push(serde_json::json!({
            "tag": "img",
            "img_key": image_key,
            "alt": {
                "tag": "plain_text",
                "content": if alt.is_empty() { title } else { &alt }
            }
        }));
    }
    if let Some(text) = text {
        let rendered_text = if let Some(feishu) = client.feishu() {
            render_agent_markdown_for_feishu(
                &feishu,
                provider,
                text,
                provider_agent_work_dir(provider).as_deref(),
            )
            .await
        } else {
            text.to_string()
        };
        let rendered_text =
            crate::im_gateway::markdown_converter::convert_to_feishu_markdown(&rendered_text);
        elements.push(serde_json::json!({
            "tag": "markdown",
            "content": rendered_text
        }));
    }

    Ok(serde_json::json!({
        "config": {
            "wide_screen_mode": true
        },
        "header": {
            "template": "blue",
            "title": {
                "tag": "plain_text",
                "content": title
            }
        },
        "elements": elements
    }))
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

pub(super) async fn handle_routes(
    req: Request<Incoming>,
    service: &ImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');

    // GET /routes  |  POST /routes
    if rest.is_empty() {
        return match *req.method() {
            Method::GET => {
                let routes = service.route_store.list();
                json_response(&routes)
            }
            Method::POST => {
                let mut route: ImRoute = match read_body_json(req).await {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
                let now = now_ms();
                if route.created_at == 0 {
                    route.created_at = now;
                }
                route.updated_at = now;
                match service.route_store.add(route) {
                    Ok(()) => json_response(&serde_json::json!({"success": true})),
                    Err(e) => error_response(StatusCode::BAD_REQUEST, &e.to_string()),
                }
            }
            _ => method_not_allowed(),
        };
    }

    // Sub-paths: /:id, /:id/pause, /:id/resume
    if let Some(id_and_rest) = rest.strip_prefix('/') {
        // /:id/pause
        if let Some(id) = extract_segment_before(id_and_rest, "/pause") {
            return handle_route_pause(req, service, id).await;
        }
        // /:id/resume
        if let Some(id) = extract_segment_before(id_and_rest, "/resume") {
            return handle_route_resume(req, service, id).await;
        }
        // /:id
        let id = id_and_rest.split('/').next().unwrap_or(id_and_rest);
        if !id.is_empty() && !id.contains('/') {
            return handle_route_by_id(req, service, id).await;
        }
    }

    error_response(StatusCode::NOT_FOUND, "Route endpoint not found")
}

pub(super) async fn handle_route_by_id(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    match *req.method() {
        Method::PATCH => {
            let patch: serde_json::Value = match read_body_json(req).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let Some(mut existing) = service.route_store.get(id) else {
                return error_response(StatusCode::NOT_FOUND, "Route not found");
            };
            apply_route_patch(&mut existing, &patch);
            match service.route_store.update(existing) {
                Ok(()) => json_response(&serde_json::json!({"success": true})),
                Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            }
        }
        Method::DELETE => match service.route_store.delete(id) {
            Ok(()) => json_response(&serde_json::json!({"success": true})),
            Err(e) => error_response(StatusCode::NOT_FOUND, &e.to_string()),
        },
        _ => method_not_allowed(),
    }
}

pub(super) async fn handle_route_pause(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let Some(mut route) = service.route_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Route not found");
    };
    route.enabled = false;
    route.updated_at = now_ms();
    match service.route_store.update(route) {
        Ok(()) => json_response(&serde_json::json!({"success": true, "enabled": false})),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

pub(super) async fn handle_route_resume(
    req: Request<Incoming>,
    service: &ImGatewayService,
    id: &str,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let Some(mut route) = service.route_store.get(id) else {
        return error_response(StatusCode::NOT_FOUND, "Route not found");
    };
    route.enabled = true;
    route.updated_at = now_ms();
    match service.route_store.update(route) {
        Ok(()) => json_response(&serde_json::json!({"success": true, "enabled": true})),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod sanitize_tests {
    use super::*;

    #[test]
    fn sanitize_im_text_strips_c0_controls_and_del_while_preserving_whitespace_utf8_and_markdown() {
        let dirty = "Hello\x07world\x08!\x00\x01\x0b\x0c\x1b\x7f\n\t第二行\r\n**加粗** `code` 🚀👨‍💻";
        assert_eq!(
            sanitize_im_text(dirty),
            "Helloworld!\n\t第二行\r\n**加粗** `code` 🚀👨‍💻"
        );
        assert_eq!(sanitize_im_text("\x07\x08\x00"), "");
    }

    #[test]
    fn sanitize_send_message_request_cleans_parts_legacy_text_rich_card_and_follow_ups() {
        let mut req = SendMessageRequest {
            require_native: false,
            provider_id: Some("feishu-main".to_string()),
            target_id: None,
            msg_type: "text".to_string(),
            content: serde_json::json!({ "text": "obj\x07text\nline2" }),
            text: Some("body\x08text\t🚀".to_string()),
            card: None,
            image: None,
            rich_card: Some(SendRichCardRequest {
                title: Some("标题\x07".to_string()),
                text: Some("正文\x08\r\n`md`".to_string()),
                image_key: None,
                image: None,
                image_alt: Some("alt\x00img".to_string()),
            }),
            destination: None,
            parts: vec![
                SendPartRequest::Text {
                    text: "plain\x07\x08\n中文".to_string(),
                },
                SendPartRequest::Post {
                    text: "post\x07`a`\x08`b`\n🚀".to_string(),
                },
                SendPartRequest::Markdown {
                    text: "md\x00\x1b\t**ok**".to_string(),
                },
                SendPartRequest::Image {
                    image_key: "img_1".to_string(),
                },
            ],
            reply_to_message_id: None,
            reply_in_thread: false,
            idempotency_key: None,
            follow_ups: vec!["下一步\x07？".to_string()],
        };

        sanitize_send_message_request(&mut req);

        assert_eq!(req.content, serde_json::json!({ "text": "objtext\nline2" }));
        assert_eq!(req.text.as_deref(), Some("bodytext\t🚀"));
        let rc = req.rich_card.as_ref().unwrap();
        assert_eq!(rc.title.as_deref(), Some("标题"));
        assert_eq!(rc.text.as_deref(), Some("正文\r\n`md`"));
        assert_eq!(rc.image_alt.as_deref(), Some("altimg"));
        assert_eq!(req.follow_ups, vec!["下一步？".to_string()]);
        match &req.parts[0] {
            SendPartRequest::Text { text } => assert_eq!(text, "plain\n中文"),
            other => panic!("unexpected part: {other:?}"),
        }
        match &req.parts[1] {
            SendPartRequest::Post { text } => assert_eq!(text, "post`a``b`\n🚀"),
            other => panic!("unexpected part: {other:?}"),
        }
        match &req.parts[2] {
            SendPartRequest::Markdown { text } => assert_eq!(text, "md\t**ok**"),
            other => panic!("unexpected part: {other:?}"),
        }

        // Also cover direct Value::String content when msg_type == "text".
        let mut string_content_req = SendMessageRequest {
            require_native: false,
            provider_id: Some("feishu-main".to_string()),
            target_id: None,
            msg_type: "text".to_string(),
            content: serde_json::Value::String("raw\x07\x08\nok".to_string()),
            text: None,
            card: None,
            image: None,
            rich_card: None,
            destination: None,
            parts: vec![],
            reply_to_message_id: None,
            reply_in_thread: false,
            idempotency_key: None,
            follow_ups: vec![],
        };
        sanitize_send_message_request(&mut string_content_req);
        assert_eq!(
            string_content_req.content,
            serde_json::Value::String("raw\nok".to_string())
        );

        // A part containing only disallowed control chars becomes empty and fails validation.
        let mut only_controls = SendMessageRequest {
            require_native: false,
            provider_id: Some("feishu-main".to_string()),
            target_id: None,
            msg_type: "interactive".to_string(),
            content: serde_json::Value::Null,
            text: None,
            card: None,
            image: None,
            rich_card: None,
            destination: Some(SendDestinationRequest::Owner),
            parts: vec![SendPartRequest::Post {
                text: "\x07\x08\x00".to_string(),
            }],
            reply_to_message_id: None,
            reply_in_thread: false,
            idempotency_key: None,
            follow_ups: vec![],
        };
        sanitize_send_message_request(&mut only_controls);
        assert!(validate_send_part(&only_controls.parts[0]).is_err());
    }
}

// ---------------------------------------------------------------------------
