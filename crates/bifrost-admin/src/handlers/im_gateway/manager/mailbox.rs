use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use serde::Deserialize;

use crate::handlers::{
    error_response, json_response, json_response_with_status, method_not_allowed, BoxBody,
};
use crate::im_gateway::manager_mailbox::{
    worker_notify_cooldown_ms, worker_notify_max_per_task, MailboxAckOutcome, MailboxDeliveryMode,
    MailboxMessageKind, MailboxReadOutcome, MailboxSenderKind, MailboxStatus, NewMailboxMessage,
    MAX_MAILBOX_BODY_BYTES,
};
use crate::im_gateway::manager_store::WORKER_SESSION_KEY_PREFIX;
use crate::im_gateway::manager_workspace::resolve_manager_workspace_path;
use crate::im_gateway::peer_registry::{
    is_excluded_peer_session_key, is_session_trusted_owner_for_peer_access, normalize_workspace_dir,
};
use crate::im_gateway::session_state::load_latest_session_state;
use crate::im_gateway::types::ImProviderType;

use super::super::*;
use super::callbacks::{CallbackRoute, MailboxCallbackNotice};
use super::peer_sessions::resolve_session_workspace_dir;

const DEFAULT_MAILBOX_LIST_LIMIT: usize = 20;
const MAX_MAILBOX_LIST_LIMIT: usize = 100;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMailboxRequest {
    #[serde(default)]
    from_kind: Option<String>,
    #[serde(default, alias = "fromSession", alias = "fromSessionKey")]
    from_id: Option<String>,
    #[serde(default, alias = "taskId")]
    from_task_id: Option<String>,
    #[serde(default)]
    from_label: Option<String>,
    #[serde(default, alias = "to", alias = "toSession")]
    to_session_key: Option<String>,
    #[serde(default, alias = "provider")]
    provider_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    topic: Option<String>,
    #[serde(alias = "message")]
    body: String,
    #[serde(default, alias = "mode")]
    delivery_mode: Option<String>,
    #[serde(default)]
    notify: Option<bool>,
    #[serde(default)]
    silent: Option<bool>,
    #[serde(default)]
    dedupe_key: Option<String>,
    #[serde(default)]
    hop_count: Option<u32>,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AckMailboxRequest {
    #[serde(default)]
    mail_ids: Vec<String>,
    #[serde(default)]
    mail_id: Option<String>,
    #[serde(default, alias = "session")]
    session_key: Option<String>,
}

fn parse_decoded_query_params(query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

pub(super) async fn handle_manager_mailbox(
    req: Request<Incoming>,
    service: &SharedImGatewayService,
    rest: &str,
) -> Response<BoxBody> {
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return match *req.method() {
            Method::GET => handle_list_mailbox(&req, service),
            _ => method_not_allowed(),
        };
    }
    if rest == "/send" {
        return match *req.method() {
            Method::POST => handle_send_mailbox(req, service).await,
            _ => method_not_allowed(),
        };
    }
    if rest == "/ack" {
        return match *req.method() {
            Method::POST => handle_ack_mailbox(req, service).await,
            _ => method_not_allowed(),
        };
    }
    if let Some(encoded_mail_id) = rest.strip_prefix('/') {
        if !encoded_mail_id.is_empty() && !encoded_mail_id.contains('/') {
            return match *req.method() {
                Method::GET => handle_read_mailbox(&req, service, encoded_mail_id),
                _ => method_not_allowed(),
            };
        }
    }
    error_response(StatusCode::NOT_FOUND, "Mailbox endpoint not found")
}

fn resolve_callback_route_for_session(
    service: &ImGatewayService,
    provider_id: &str,
    session_key: &str,
) -> CallbackRoute {
    if let Ok(Some(binding)) = service.group_context_store.binding_by_session(session_key) {
        let thread_id = session_key
            .split_once(":thread:")
            .map(|(_, tid)| tid.trim().to_string())
            .filter(|s| !s.is_empty());
        return CallbackRoute {
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some(binding.chat_id),
            im_reply_to_message_id: None,
            im_reply_in_thread: thread_id.is_some(),
            im_thread_id: thread_id,
        }
        .normalized();
    }

    if let Some(group_rest) = session_key.split_once(":group:").map(|(_, r)| r) {
        let (chat_id, thread_id) = match group_rest.split_once(":thread:") {
            Some((cid, tid)) => (
                cid.trim().to_string(),
                Some(tid.trim().to_string()).filter(|s| !s.is_empty()),
            ),
            None => (group_rest.trim().to_string(), None),
        };
        if !chat_id.is_empty() {
            return CallbackRoute {
                im_receive_id_type: Some("chat_id".to_string()),
                im_receive_id: Some(chat_id),
                im_reply_to_message_id: None,
                im_reply_in_thread: thread_id.is_some(),
                im_thread_id: thread_id,
            }
            .normalized();
        }
    }

    if let Some((_, uid)) = session_key.split_once(':') {
        let uid = uid.trim();
        if !uid.is_empty() && !uid.contains(':') {
            return CallbackRoute {
                im_receive_id_type: Some("open_id".to_string()),
                im_receive_id: Some(uid.to_string()),
                ..Default::default()
            }
            .normalized();
        }
    }

    if let Some(provider) = service.provider_store.get(provider_id) {
        if let Some(owner) = provider
            .owner_open_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let id_type = match provider.provider_type {
                ImProviderType::Feishu | ImProviderType::Weixin | ImProviderType::WeChat => {
                    "open_id"
                }
                ImProviderType::Webhook => "target",
            };
            return CallbackRoute {
                im_receive_id_type: Some(id_type.to_string()),
                im_receive_id: Some(owner.to_string()),
                ..Default::default()
            }
            .normalized();
        }
    }

    CallbackRoute::default()
}

async fn handle_send_mailbox(
    req: Request<Incoming>,
    service: &SharedImGatewayService,
) -> Response<BoxBody> {
    let payload: SendMailboxRequest = match read_body_json(req).await {
        Ok(value) => value,
        Err(resp) => return resp,
    };

    let body = payload.body.trim();
    if body.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Mailbox message body is required");
    }
    if body.len() > MAX_MAILBOX_BODY_BYTES {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!(
                "Mailbox message body exceeds limit of {} bytes",
                MAX_MAILBOX_BODY_BYTES
            ),
        );
    }
    if payload.notify == Some(true) && payload.silent == Some(true) {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Cannot specify both notify=true and silent=true",
        );
    }

    let from_kind = match payload
        .from_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match MailboxSenderKind::parse(raw) {
            Some(kind) => kind,
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Invalid fromKind '{raw}' (expected 'manager' or 'worker')"),
                );
            }
        },
        None => {
            if payload
                .from_task_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
            {
                MailboxSenderKind::Worker
            } else {
                MailboxSenderKind::Manager
            }
        }
    };

    let kind = match payload
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match MailboxMessageKind::parse(raw) {
            Some(k) => k,
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "Invalid kind '{raw}' (expected 'progress', 'alert', 'handoff', or 'note')"
                    ),
                );
            }
        },
        None => match from_kind {
            MailboxSenderKind::Worker => MailboxMessageKind::Progress,
            MailboxSenderKind::Manager => MailboxMessageKind::Note,
        },
    };

    let default_mode = match from_kind {
        MailboxSenderKind::Manager => MailboxDeliveryMode::Inbox,
        MailboxSenderKind::Worker => MailboxDeliveryMode::Notify,
    };
    let delivery_mode = if let Some(raw) = payload
        .delivery_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match MailboxDeliveryMode::parse(raw) {
            Some(m) => m,
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Invalid deliveryMode '{raw}' (expected 'inbox' or 'notify')"),
                );
            }
        }
    } else if payload.notify == Some(true) {
        MailboxDeliveryMode::Notify
    } else if payload.silent == Some(true) {
        MailboxDeliveryMode::Inbox
    } else {
        default_mode
    };

    let (
        workspace_dir,
        provider_id,
        to_session_key,
        from_id,
        from_label,
        effective_hop,
        callback_route,
    ) = match from_kind {
        MailboxSenderKind::Worker => {
            let task_id = payload
                .from_task_id
                .as_deref()
                .or(payload.from_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(task_id) = task_id else {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "fromTaskId (or fromId) is required for worker mailbox reports",
                );
            };
            let task = match service.manager_store.get_task(task_id) {
                Ok(Some(task)) => task,
                Ok(None) => {
                    return error_response(
                        StatusCode::NOT_FOUND,
                        &format!("Managed worker task '{task_id}' not found"),
                    );
                }
                Err(error) => {
                    return error_response(StatusCode::INTERNAL_SERVER_ERROR, &error);
                }
            };
            if let Some(req_to) = payload
                .to_session_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if req_to != task.parent_session_key {
                    return error_response(
                        StatusCode::FORBIDDEN,
                        "Worker can only report to its own parent Manager session",
                    );
                }
            }
            if let Some(req_pid) = payload
                .provider_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if req_pid != task.provider_id {
                    return error_response(
                        StatusCode::FORBIDDEN,
                        "Worker providerId does not match the task's owning provider",
                    );
                }
            }
            let target_session = task.parent_session_key.trim().to_string();
            if target_session.is_empty() || is_excluded_peer_session_key(&target_session) {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Worker parent session key is missing or invalid",
                );
            }
            let ws_path = resolve_session_workspace_dir(service, &target_session)
                .or_else(|| {
                    service
                        .provider_store
                        .get(&task.provider_id)
                        .map(|p| resolve_manager_workspace_path(&service.data_dir, &p).0)
                })
                .unwrap_or_else(|| PathBuf::from(&task.work_dir));
            let normalized_ws = normalize_workspace_dir(&ws_path);
            let label = payload
                .from_label
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| Some(task.name.clone()));
            let task_route = CallbackRoute {
                im_receive_id_type: task.im_receive_id_type.clone(),
                im_receive_id: task.im_receive_id.clone(),
                im_reply_to_message_id: task.im_reply_to_message_id.clone(),
                im_reply_in_thread: task.should_reply_in_thread(),
                im_thread_id: task.im_thread_id.clone(),
            }
            .normalized();
            let route = if task_route.im_receive_id.is_some() {
                task_route
            } else {
                resolve_callback_route_for_session(service, &task.provider_id, &target_session)
            };
            (
                normalized_ws,
                task.provider_id.clone(),
                target_session,
                task.task_id,
                label,
                0u32,
                route,
            )
        }
        MailboxSenderKind::Manager => {
            let from_session = payload
                .from_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(from_session) = from_session else {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "fromId (fromSession) is required for manager mailbox sends",
                );
            };
            let to_session = payload
                .to_session_key
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(to_session) = to_session else {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "toSessionKey is required for manager mailbox sends",
                );
            };
            if from_session.starts_with(WORKER_SESSION_KEY_PREFIX) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Worker sessions cannot spoof manager identity; use worker report instead",
                );
            }
            if is_excluded_peer_session_key(from_session)
                || is_excluded_peer_session_key(to_session)
            {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Invalid or unsupported mailbox session key",
                );
            }
            if from_session == to_session {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "Cannot send a mailbox message to the same session",
                );
            }

            // Security boundary: validate sender trust BEFORE looking up target session so
            // low-trust/non-Owner sessions can neither send notify to Owner nor probe peers.
            let from_state = load_latest_session_state(from_session, None, None);
            if !is_session_trusted_owner_for_peer_access(
                from_session,
                from_state.as_ref(),
                &service.provider_store,
                &service.group_context_store,
            ) {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Sender session is not authorized for cross-session workspace mailbox delivery",
                );
            }

            let Some(from_ws) = resolve_session_workspace_dir(service, from_session) else {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Sender session has no associated workspace directory",
                );
            };
            let Some(to_ws) = resolve_session_workspace_dir(service, to_session) else {
                return error_response(
                    StatusCode::NOT_FOUND,
                    &format!("Target Manager session '{to_session}' not found"),
                );
            };
            let from_ws_norm = normalize_workspace_dir(&from_ws);
            let to_ws_norm = normalize_workspace_dir(&to_ws);
            if from_ws_norm.is_empty() || from_ws_norm != to_ws_norm {
                return error_response(
                    StatusCode::FORBIDDEN,
                    "Cross-workspace mailbox delivery is forbidden",
                );
            }

            let to_state = load_latest_session_state(to_session, None, None);
            let target_provider_id = to_state
                .as_ref()
                .and_then(|s| s.provider_id.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| super::infer_provider_id_from_session_key(to_session))
                .or_else(|| {
                    payload
                        .provider_id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| "unknown".to_string());

            let active_hop = service.manager_callbacks.active_hop_count(from_session);
            let effective_hop = payload.hop_count.unwrap_or(0).max(active_hop);
            let route =
                resolve_callback_route_for_session(service, &target_provider_id, to_session);

            (
                to_ws_norm,
                target_provider_id,
                to_session.to_string(),
                from_session.to_string(),
                payload.from_label,
                effective_hop,
                route,
            )
        }
    };

    let ttl_ms = payload
        .ttl_secs
        .filter(|v| *v > 0)
        .map(|s| s.min(30 * 24 * 60 * 60).saturating_mul(1_000));

    let outcome = match service.manager_store.send_mailbox_message(
        NewMailboxMessage {
            mail_id: None,
            workspace_dir,
            provider_id: provider_id.clone(),
            to_session_key: to_session_key.clone(),
            from_kind,
            from_id,
            from_label,
            kind,
            topic: payload.topic,
            body: body.to_string(),
            delivery_mode,
            dedupe_key: payload.dedupe_key,
            hop_count: effective_hop,
            ttl_ms,
        },
        now_ms(),
        worker_notify_cooldown_ms(),
        worker_notify_max_per_task(),
    ) {
        Ok(outcome) => outcome,
        Err(error) => return error_response(StatusCode::BAD_REQUEST, &error),
    };

    let mut woke = false;
    if outcome.should_notify && service.provider_store.get(&provider_id).is_some() {
        let notice = MailboxCallbackNotice::from_message(&outcome.message);
        service
            .manager_callbacks
            .enqueue_mailbox_notify(
                Arc::clone(service),
                provider_id,
                to_session_key,
                callback_route,
                notice,
            )
            .await;
        woke = true;
    }

    let status = if outcome.deduplicated {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    json_response_with_status(
        status,
        &serde_json::json!({
            "success": true,
            "message": outcome.message,
            "woke": woke,
            "deduplicated": outcome.deduplicated,
            "rateLimited": outcome.rate_limited,
            "downgradedToInbox": outcome.downgraded_to_inbox,
        }),
    )
}

fn handle_list_mailbox(
    req: &Request<Incoming>,
    service: &SharedImGatewayService,
) -> Response<BoxBody> {
    let params = parse_decoded_query_params(req.uri().query().unwrap_or_default());
    let session_key = params
        .get("session_key")
        .or_else(|| params.get("sessionKey"))
        .or_else(|| params.get("session"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let Some(session_key) = session_key else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "session_key query parameter is required",
        );
    };
    if let Some(req_session) = params
        .get("requester_session")
        .or_else(|| params.get("requesterSession"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if req_session != session_key {
            return error_response(
                StatusCode::FORBIDDEN,
                "Requester session is only authorized to list its own mailbox",
            );
        }
    }

    let raw_status = params
        .get("status")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("unread");
    let status_filter = if raw_status.eq_ignore_ascii_case("all") {
        None
    } else {
        match MailboxStatus::parse(raw_status) {
            Some(s) => Some(s),
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!(
                        "Invalid status '{raw_status}' (expected 'unread', 'read', 'acked', or 'all')"
                    ),
                );
            }
        }
    };

    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_MAILBOX_LIST_LIMIT)
        .clamp(1, MAX_MAILBOX_LIST_LIMIT);

    match service
        .manager_store
        .list_mailbox_messages(session_key, status_filter, limit, now_ms())
    {
        Ok(messages) => json_response(&serde_json::json!({
            "sessionKey": session_key,
            "status": raw_status.to_ascii_lowercase(),
            "messages": messages,
        })),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    }
}

fn handle_read_mailbox(
    req: &Request<Incoming>,
    service: &SharedImGatewayService,
    encoded_mail_id: &str,
) -> Response<BoxBody> {
    let mail_id = match urlencoding::decode(encoded_mail_id) {
        Ok(value) => value.into_owned(),
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid URL-encoded mail_id"),
    };
    let mail_id = mail_id.trim();
    if mail_id.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "mail_id is required");
    }

    let params = parse_decoded_query_params(req.uri().query().unwrap_or_default());
    let expected_session = params
        .get("session_key")
        .or_else(|| params.get("sessionKey"))
        .or_else(|| params.get("session"))
        .or_else(|| params.get("requester_session"))
        .or_else(|| params.get("requesterSession"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let mark_read = params
        .get("mark_read")
        .or_else(|| params.get("markRead"))
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "false" | "0" | "no"))
        .unwrap_or(true);

    match service
        .manager_store
        .read_mailbox_message(mail_id, expected_session, mark_read, now_ms())
    {
        Ok(MailboxReadOutcome::Found(message)) => json_response(&serde_json::json!({
            "message": message,
        })),
        Ok(MailboxReadOutcome::NotFound) => error_response(
            StatusCode::NOT_FOUND,
            &format!("Mailbox message '{mail_id}' not found"),
        ),
        Ok(MailboxReadOutcome::Forbidden) => error_response(
            StatusCode::FORBIDDEN,
            "Session is not authorized to read another session's mailbox message",
        ),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    }
}

async fn handle_ack_mailbox(
    req: Request<Incoming>,
    service: &SharedImGatewayService,
) -> Response<BoxBody> {
    let payload: AckMailboxRequest = match read_body_json(req).await {
        Ok(value) => value,
        Err(resp) => return resp,
    };

    let mut ids = payload.mail_ids;
    if let Some(single) = payload.mail_id {
        if !single.trim().is_empty() {
            ids.push(single);
        }
    }
    ids.retain(|s| !s.trim().is_empty());
    if ids.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "At least one mailId in mailIds is required",
        );
    }

    let expected_session = payload
        .session_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match service
        .manager_store
        .ack_mailbox_messages(&ids, expected_session, now_ms())
    {
        Ok(MailboxAckOutcome::Acked {
            messages,
            not_found_ids,
        }) => json_response(&serde_json::json!({
            "success": true,
            "ackedCount": messages.len(),
            "messages": messages,
            "notFoundIds": not_found_ids,
        })),
        Ok(MailboxAckOutcome::Forbidden) => error_response(
            StatusCode::FORBIDDEN,
            "Session is not authorized to ack another session's mailbox message",
        ),
        Err(error) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &error),
    }
}

#[cfg(test)]
#[path = "mailbox_tests.rs"]
mod tests;
