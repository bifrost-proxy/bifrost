use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use base64::Engine as _;
use http_body_util::BodyExt;
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use parking_lot::RwLock;
use serde::Deserialize;
use tokio::sync::{mpsc, Mutex as AsyncMutex};
use tracing::{debug, error, info, warn};

use crate::handlers::{
    error_response, full_body, json_response, json_response_with_status, method_not_allowed,
    BoxBody,
};
use crate::im_gateway::event_router::ImEventRouter;
use crate::im_gateway::progress_card::ImAgentProgressRegistry;
use crate::im_gateway::provider::ImProvider;
use crate::im_gateway::types::{
    normalize_provider_base_url, ImEvent, ImFileAttachment, ImImageAttachment, ImMessageLog,
    ImProviderAgentConfig, ImProviderConfig, ImProviderType, ImRoute, ImRouteAction, ImSchedule,
    ImTarget, MessageDirection, MessageStatus,
};
use crate::im_gateway::weixin::WeixinProvider;
use crate::im_gateway::{
    ImAgentConfigStore, ImAgentSessionManager, ImConnectionManager, ImEventStore,
    ImGroupContextStore, ImMessageLogStore, ImProviderStore, ImRouteStore, ImRunStore,
    ImScheduleStore, ImScheduler, ImTargetStore, SessionQueueManager,
};
use bifrost_agent::persistence::ConversationRecorder;
use bifrost_agent::{PlanStep, SessionDetail, ToolCallLog};

mod agent_api;
mod agent_chat;
mod agent_chat_concurrent;
mod agent_chat_model_commands;
mod agent_chat_progress;
mod agent_chat_thread_commands;
mod agent_choice_card;
mod agent_outbound_context;
mod agent_reply;
mod agent_reply_target;
mod busy_message_mode;
mod chat_gateway;
mod chat_ops;
mod debug_inbound;
mod event_loop;
#[cfg(test)]
#[cfg(test)]
pub(crate) use event_loop::{
    attach_manager_plugin_lease_and_instructions,
    attach_manager_plugin_lease_and_instructions_with_owner,
};
mod feishu_auto_thread;
mod feishu_group_permission;
pub(crate) mod manager;
mod message_ops;
mod messages;
mod owner_approval;
#[cfg(test)]
mod owner_approval_tests;
mod plugin_reply;
mod providers;
pub(crate) mod schedules;
pub(crate) mod security;
mod service;
mod thread_auto_follow;
mod utils;
mod view_preview;

#[cfg(test)]
mod tests;

use crate::im_gateway::external_cli::managed_instructions;
#[allow(unused_imports)]
use agent_api::*;
use agent_chat::*;
use agent_chat_concurrent::*;
use agent_chat_model_commands::*;
#[cfg(test)]
use agent_chat_progress::*;
use agent_chat_thread_commands::*;
use agent_choice_card::*;
use agent_outbound_context::*;
use agent_reply::*;
use agent_reply_target::*;
use busy_message_mode::*;
use event_loop::*;
use feishu_auto_thread::*;
use feishu_group_permission::*;
#[allow(unused_imports)]
use messages::*;
pub(crate) use messages::{
    handle_messages_send_body, handle_messages_upload_body, SendMessageRequest,
    UploadMessageMetadata, UploadMessageRequest,
};
pub(crate) use owner_approval::evaluate_internal_owner_approval_check_local;
use providers::*;
use schedules::*;
use service::{
    save_pending_feishu_setups, FeishuSetupBrand, ImProviderClient, PendingFeishuSetup,
    PendingWeixinLogin, AGENT_REPLY_IMAGE_UPLOAD_CACHE, IMAGE_ONLY_AGENT_PROMPT,
    MAX_AGENT_ATTACHMENTS_PER_MESSAGE, MAX_AGENT_REPLY_IMAGE_BYTES,
    MAX_FEISHU_REFERENCED_FILE_BYTES, MAX_FEISHU_REFERENCED_TOTAL_FILE_BYTES,
};
pub use service::{ImGatewayService, SharedImGatewayService};
use utils::*;

pub(crate) async fn start_provider_event_connection_runtime(
    service: &ImGatewayService,
    provider_id: &str,
) -> Result<(), String> {
    providers::start_provider_event_connection(service, provider_id).await
}

pub(crate) fn provider_runtime_status_value(
    service: &ImGatewayService,
    provider_id: &str,
) -> Result<serde_json::Value, String> {
    let provider = service.provider_store.get(provider_id);
    let status = service.connection_manager.get_status(provider_id);
    if provider.is_none() && status.is_none() {
        return Err("Provider not found".to_string());
    }
    let mut value = serde_json::to_value(status.unwrap_or_default())
        .map_err(|error| format!("serialize provider runtime status: {error}"))?;
    if let Some(provider) = provider.filter(|provider| {
        provider.provider_type == crate::im_gateway::types::ImProviderType::Weixin
    }) {
        let owner_id = provider.owner_open_id.as_deref().unwrap_or_default();
        let send_ready = !owner_id.is_empty()
            && service
                .connection_manager
                .weixin_provider()
                .send_ready_for_user(&provider, owner_id);
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "send_ready".to_string(),
                serde_json::Value::Bool(send_ready),
            );
            if !send_ready {
                object.insert(
                    "send_ready_reason".to_string(),
                    serde_json::Value::String(
                        "awaiting an inbound message context token".to_string(),
                    ),
                );
            }
        }
    }
    Ok(value)
}

#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuntimeConfigReloadReport {
    kept_provider_ids: Vec<String>,
    started_provider_ids: Vec<String>,
    reconnected_provider_ids: Vec<String>,
    stopped_provider_ids: Vec<String>,
    failed_providers: Vec<(String, String)>,
}

impl RuntimeConfigReloadReport {
    pub(crate) fn has_failures(&self) -> bool {
        !self.failed_providers.is_empty()
    }
}

/// Reconcile persisted IM configuration inside the existing worker process.
///
/// The scheduler and stores already read persisted state dynamically. This
/// method wakes the scheduler immediately and only replaces provider
/// transports whose transport-specific inputs changed. Provider event
/// pipelines are intentionally retained so an active Agent/Runner turn is not
/// aborted by an unrelated configuration edit.
pub(crate) async fn reload_runtime_config(
    service: &ImGatewayService,
    manual_provider_ids: &[String],
) -> RuntimeConfigReloadReport {
    use std::collections::{HashMap, HashSet};

    service.scheduler.notify_reschedule();

    let provider_configs = service
        .provider_store
        .list()
        .into_iter()
        .map(|provider| (provider.id.clone(), provider))
        .collect::<HashMap<_, _>>();
    let manual_provider_ids = manual_provider_ids
        .iter()
        .map(|provider_id| provider_id.trim())
        .filter(|provider_id| !provider_id.is_empty())
        .collect::<HashSet<_>>();
    let desired_provider_ids = provider_configs
        .values()
        .filter(|provider| {
            service::should_run_provider_event_connection(provider)
                || manual_provider_ids.contains(provider.id.as_str())
        })
        .map(|provider| provider.id.clone())
        .collect::<HashSet<_>>();

    let mut report = RuntimeConfigReloadReport::default();
    for provider_id in service.connection_manager.provider_ids() {
        if !desired_provider_ids.contains(&provider_id) {
            service
                .connection_manager
                .stop_connection_and_wait(&provider_id)
                .await;
            report.stopped_provider_ids.push(provider_id);
        }
    }

    let mut desired_provider_ids = desired_provider_ids.into_iter().collect::<Vec<_>>();
    desired_provider_ids.sort();
    for provider_id in desired_provider_ids {
        let Some(provider) = provider_configs.get(&provider_id) else {
            continue;
        };
        if service.connection_manager.transport_matches(provider) {
            report.kept_provider_ids.push(provider_id);
            continue;
        }
        let was_present = service
            .connection_manager
            .get_status(&provider_id)
            .is_some();
        match providers::start_provider_event_connection(service, &provider_id).await {
            Ok(()) if was_present => report.reconnected_provider_ids.push(provider_id),
            Ok(()) => report.started_provider_ids.push(provider_id),
            Err(error) => report.failed_providers.push((provider_id, error)),
        }
    }
    report
}

pub async fn handle_im_gateway(
    req: Request<Incoming>,
    service: Option<SharedImGatewayService>,
    path: &str,
) -> Response<BoxBody> {
    let Some(service) = service else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE, "IM Gateway not configured");
    };

    let sub = path.strip_prefix("/api/im-gateway").unwrap_or(path);

    // Keep the dispatcher future small on Windows, where the server runtime's
    // worker-thread stack is comparatively limited. These handlers contain
    // large request/stream state machines; boxing at this admin-only boundary
    // also prevents one growing branch from inflating every other route.
    if sub == "/manager/security" {
        return Box::pin(security::handle(req, &service)).await;
    }
    if sub == "/view-preview" {
        return Box::pin(view_preview::handle(req, &service)).await;
    }
    if let Some(rest) = sub.strip_prefix("/attachments") {
        return Box::pin(utils::handle_attachment(req, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/providers") {
        return Box::pin(providers::handle_providers(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/targets") {
        return Box::pin(messages::handle_targets(req, &service, rest)).await;
    }
    if sub == "/messages/send" || sub == "/messages/send/" {
        return Box::pin(messages::handle_messages_send(req, &service)).await;
    }
    if sub == "/messages/upload" || sub == "/messages/upload/" {
        return Box::pin(messages::handle_messages_upload(req, &service)).await;
    }
    if let Some(rest) = sub.strip_prefix("/messages") {
        return Box::pin(message_ops::handle_message_ops(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/routes") {
        return Box::pin(messages::handle_routes(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/agent") {
        return Box::pin(agent_api::handle_agent(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/manager") {
        return Box::pin(manager::handle_manager(req, &service, rest)).await;
    }
    if sub == "/chats" || sub.starts_with("/chats/") {
        let rest = sub.strip_prefix("/chats").unwrap_or("");
        return Box::pin(chat_ops::handle_chats(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/threads") {
        return Box::pin(chat_ops::handle_threads(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/pins") {
        return Box::pin(chat_ops::handle_pins(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/chat") {
        return Box::pin(chat_gateway::handle_chat_gateway(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/debug") {
        return Box::pin(debug_inbound::handle_debug(req, &service, rest)).await;
    }
    if let Some(rest) = sub.strip_prefix("/schedules") {
        return Box::pin(schedules::handle_schedules(req, &service, rest)).await;
    }
    if sub == "/internal/owner-approval/check" || sub == "/internal/owner-approval/check/" {
        return Box::pin(owner_approval::handle_internal_owner_approval_check(
            req, &service,
        ))
        .await;
    }
    if let Some(rest) = sub.strip_prefix("/history") {
        return utils::handle_history(&req, &service, rest);
    }

    error_response(StatusCode::NOT_FOUND, "IM Gateway endpoint not found")
}
