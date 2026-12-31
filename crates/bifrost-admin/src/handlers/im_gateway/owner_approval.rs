use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Local, TimeZone};
use hyper::{body::Incoming, Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use tracing::{debug, info, warn};

use crate::im_gateway::external_cli::{
    AppServerApprovalDecision, AppServerApprovalHandler, AppServerApprovalRequest,
    ExternalCliRunRequest, ExternalCliTransport, CLAUDE_CODE_ADAPTER, TRAEX_ADAPTER,
};
use crate::im_gateway::feishu::card_action::{
    build_feishu_signed_button_value, FeishuChoiceCardBinding,
};
use crate::im_gateway::owner_auth::{
    build_thread_scope_key, coordinator::OwnerApprovalCardSettlement,
    is_owner_control_command_blocking_takeover, is_pure_owner_continue_ack,
    requires_owner_authorization_gate, resolve_caller_role, ActionClassificationInput,
    ActiveTurnApprovalContext, ApprovalCheckResponse, ApprovalDeliveryOutcome, CallerRole,
    OwnerApprovalCardDeliverer, OwnerApprovalCoordinator, OwnerApprovalDecision,
    OwnerApprovalPrompt, OwnerApprovalResolveOutcome, RiskTier, TurnApprovalLease,
    OWNER_APPROVAL_TOKEN_ENV, OWNER_APPROVAL_TURN_ID_ENV, OWNER_APPROVAL_URL_ENV,
};

use super::*;

const NON_SENSITIVE_GROUP_DM_NOTICE: &str =
    "🔒 该操作涉及敏感数据读/写，已私聊发送授权卡片给设备 Owner 确认，请稍候。";
/// Approval cards default to unlimited wait, so signed callback buttons use a
/// long 30-day TTL rather than expiring while the Owner is away.
const OWNER_APPROVAL_CARD_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Claude Code PreToolUse command hooks default to a 60s timeout unless
/// `timeout` (seconds) is explicitly specified; set 24h so human approval does
/// not prematurely time out.
const CLAUDE_PRETOOLUSE_HOOK_TIMEOUT_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OwnerApprovalCallbackCommand {
    Approve {
        approval_id: String,
        decision: OwnerApprovalDecision,
    },
    RevokeGrant {
        grant_id: String,
    },
    StopSession {
        approval_id: String,
    },
}

pub(super) fn parse_owner_approval_command(text: &str) -> Option<OwnerApprovalCallbackCommand> {
    let mut parts = text.split_whitespace();
    let cmd = parts.next()?;
    if cmd.eq_ignore_ascii_case("/owner_approve") {
        let approval_id = parts.next()?.trim();
        let decision_raw = parts.next()?.trim();
        if parts.next().is_some() || approval_id.is_empty() {
            return None;
        }
        let decision = OwnerApprovalDecision::parse_action_token(decision_raw)?;
        return Some(OwnerApprovalCallbackCommand::Approve {
            approval_id: approval_id.to_string(),
            decision,
        });
    }
    if cmd.eq_ignore_ascii_case("/owner_grant_revoke") {
        let grant_id = parts.next()?.trim();
        if parts.next().is_some() || grant_id.is_empty() {
            return None;
        }
        return Some(OwnerApprovalCallbackCommand::RevokeGrant {
            grant_id: grant_id.to_string(),
        });
    }
    if cmd.eq_ignore_ascii_case("/owner_session_stop") {
        let approval_id = parts.next()?.trim();
        if parts.next().is_some() || approval_id.is_empty() {
            return None;
        }
        return Some(OwnerApprovalCallbackCommand::StopSession {
            approval_id: approval_id.to_string(),
        });
    }
    None
}

pub(super) fn format_owner_approval_summary(
    prompt: &OwnerApprovalPrompt,
    chat_name: Option<&str>,
) -> String {
    let source_desc = match (chat_name, prompt.source_chat_id.as_deref()) {
        (Some(name), Some(cid)) => format!("{name} (`{cid}`)"),
        (None, Some(cid)) => format!("`{cid}`"),
        _ => "当前会话".to_string(),
    };
    let thread_suffix = prompt
        .source_thread_id
        .as_deref()
        .map(|tid| format!(" · 话题 `{tid}`"))
        .unwrap_or_default();
    let risk_badge = match prompt.classification.risk_tier {
        RiskTier::Write => "🟠 **写操作**",
        RiskTier::SensitiveRead => "🟡 **敏感数据读**",
        RiskTier::CriticalSensitive => "🔴 **高危敏感操作**",
        RiskTier::PublicRead => "🟢 **公开只读**",
    };
    let mut lines = vec![
        "**🔐 Owner 授权审批请求**".to_string(),
        String::new(),
        format!(
            "- **发起人**：<at id=\"{}\"></at> (`{}`)",
            prompt.requester_open_id, prompt.requester_open_id
        ),
        format!("- **来源**：{source_desc}{thread_suffix}"),
        format!(
            "- **风险等级**：{risk_badge}（{}）",
            prompt.classification.reason
        ),
        format!(
            "- **操作详情**：`{}`",
            prompt.classification.redacted_preview.replace('`', "'")
        ),
    ];
    if prompt.classification.risk_tier == RiskTier::CriticalSensitive {
        lines.push(
            "- **安全限制**：高危敏感操作仅支持「允许本次」「跳过此步」或「拒绝并停止」，不提供多次或会话持续授权。"
                .to_string(),
        );
    }
    lines.join("\n")
}

pub(super) fn build_owner_approval_card(
    prompt: &OwnerApprovalPrompt,
    summary_markdown: &str,
    chat_id_for_binding: &str,
    chat_type_for_binding: &str,
    ephemeral: bool,
    signing_secret: Option<&str>,
    now_ms_val: u64,
) -> Value {
    let binding = FeishuChoiceCardBinding {
        provider_id: prompt.provider_id.clone(),
        chat_id: chat_id_for_binding.to_string(),
        chat_type: chat_type_for_binding.to_string(),
        user_id: prompt.owner_open_id.clone(),
    };
    let expires_at_ms = now_ms_val.saturating_add(OWNER_APPROVAL_CARD_TTL.as_millis() as u64);
    let aid = &prompt.approval_id;

    let mut button_specs: Vec<(&str, String, &str)> =
        vec![("允许本次", format!("/owner_approve {aid} once"), "primary")];
    if prompt.classification.risk_tier.allows_persistent_grant() {
        button_specs.push((
            "允许 5 次",
            format!("/owner_approve {aid} multi:5"),
            "default",
        ));
        button_specs.push((
            "本会话始终有效",
            format!("/owner_approve {aid} session"),
            "default",
        ));
    }
    button_specs.push(("跳过此步", format!("/owner_approve {aid} skip"), "default"));
    button_specs.push((
        "拒绝并停止",
        format!("/owner_approve {aid} deny_stop"),
        "danger",
    ));

    let columns: Vec<Value> = button_specs
        .into_iter()
        .enumerate()
        .map(|(idx, (label, command, button_type))| {
            let value = build_feishu_signed_button_value(
                &binding,
                &command,
                expires_at_ms,
                ephemeral,
                Some(label),
                signing_secret,
            );
            json!({
                "tag": "column",
                "width": "auto",
                "vertical_align": "center",
                "elements": [{
                    "tag": "button",
                    "element_id": format!("owner_approval_btn_{idx}"),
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

    json!({
        "schema": "2.0",
        "config": {
            "width_mode": "default",
            "update_multi": true
        },
        "body": {
            "elements": [
                {
                    "tag": "markdown",
                    "element_id": "owner_approval_summary",
                    "content": summary_markdown
                },
                {
                    "tag": "column_set",
                    "element_id": "owner_approval_actions",
                    "flex_mode": "none",
                    "horizontal_spacing": "8px",
                    "horizontal_align": "left",
                    "columns": columns
                }
            ]
        }
    })
}

pub(super) fn build_settled_owner_approval_card(
    settlement: &OwnerApprovalCardSettlement,
    chat_id_for_binding: &str,
    chat_type_for_binding: &str,
    ephemeral: bool,
    signing_secret: Option<&str>,
) -> Value {
    let ts_label = format_local_timestamp(settlement.resolved_at_ms);
    let settled_md = format!(
        "{}\n\n---\n**审批结果**：{}（{}）",
        settlement.summary_markdown, settlement.decision_label, ts_label
    );

    let mut elements = vec![json!({
        "tag": "markdown",
        "element_id": "owner_approval_summary",
        "content": settled_md
    })];

    let binding = FeishuChoiceCardBinding {
        provider_id: settlement.provider_id.clone(),
        chat_id: chat_id_for_binding.to_string(),
        chat_type: chat_type_for_binding.to_string(),
        user_id: settlement.owner_open_id.clone(),
    };
    let expires_at_ms = settlement
        .resolved_at_ms
        .saturating_add(OWNER_APPROVAL_CARD_TTL.as_millis() as u64);

    let mut follow_buttons: Vec<(&str, String, &str)> = Vec::new();
    if let Some(grant_id) = settlement.grant_id.as_deref() {
        follow_buttons.push((
            "撤销该授权",
            format!("/owner_grant_revoke {grant_id}"),
            "danger_text",
        ));
    }
    if settlement.include_stop_button {
        follow_buttons.push((
            "立即停止任务",
            format!("/owner_session_stop {}", settlement.approval_id),
            "danger",
        ));
    }

    if !follow_buttons.is_empty() {
        let columns: Vec<Value> = follow_buttons
            .into_iter()
            .enumerate()
            .map(|(idx, (label, command, btn_type))| {
                let value = build_feishu_signed_button_value(
                    &binding,
                    &command,
                    expires_at_ms,
                    ephemeral,
                    Some(label),
                    signing_secret,
                );
                json!({
                    "tag": "column",
                    "width": "auto",
                    "vertical_align": "center",
                    "elements": [{
                        "tag": "button",
                        "element_id": format!("owner_settled_btn_{idx}"),
                        "text": {
                            "tag": "plain_text",
                            "content": label
                        },
                        "type": btn_type,
                        "size": "small",
                        "behaviors": [{
                            "type": "callback",
                            "value": value
                        }]
                    }]
                })
            })
            .collect();
        elements.push(json!({
            "tag": "column_set",
            "element_id": "owner_settled_actions",
            "flex_mode": "none",
            "horizontal_spacing": "8px",
            "horizontal_align": "left",
            "columns": columns
        }));
    }

    json!({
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

fn format_local_timestamp(ts_ms: u64) -> String {
    let secs = (ts_ms / 1000) as i64;
    Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| ts_ms.to_string())
}

pub(super) struct FeishuOwnerApprovalDeliverer {
    client: ImProviderClient,
    provider: ImProviderConfig,
    source_event: ImEvent,
    message_log_store: Arc<ImMessageLogStore>,
    group_notice_sent: Arc<AtomicBool>,
}

impl FeishuOwnerApprovalDeliverer {
    pub(super) fn new(
        client: ImProviderClient,
        provider: ImProviderConfig,
        source_event: ImEvent,
        message_log_store: Arc<ImMessageLogStore>,
    ) -> Self {
        Self {
            client,
            provider,
            source_event,
            message_log_store,
            group_notice_sent: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl OwnerApprovalCardDeliverer for FeishuOwnerApprovalDeliverer {
    fn deliver_approval_card(
        &self,
        prompt: OwnerApprovalPrompt,
    ) -> crate::im_gateway::owner_auth::coordinator::BoxFuture<
        'static,
        Result<ApprovalDeliveryOutcome, String>,
    > {
        let client = self.client.clone();
        let provider = self.provider.clone();
        let source_event = self.source_event.clone();
        let message_log_store = Arc::clone(&self.message_log_store);
        let group_notice_sent = Arc::clone(&self.group_notice_sent);

        Box::pin(async move {
            let Some(feishu) = client.feishu() else {
                return Err("Feishu provider client unavailable".to_string());
            };
            let source_chat_id = prompt
                .source_chat_id
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let chat_info = match source_chat_id {
                Some(cid) if prompt.source_chat_type.as_deref() == Some("group") => {
                    feishu.fetch_chat_info(&provider, cid).await.ok()
                }
                _ => None,
            };
            let chat_name = chat_info.as_ref().and_then(|info| info.name.as_deref());
            let summary_md = format_owner_approval_summary(&prompt, chat_name);
            let now = now_ms();

            // 1. Smart routing: try owner-only ephemeral card in standard (non-topic, non-thread)
            //    Feishu groups when Owner is in that group.
            let is_group = prompt.source_chat_type.as_deref() == Some("group");
            let in_thread = prompt
                .source_thread_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|v| !v.is_empty());
            let allows_ephemeral = is_group
                && !in_thread
                && source_chat_id.is_some()
                && chat_info
                    .as_ref()
                    .map(|info| info.supports_ephemeral())
                    .unwrap_or(true);

            if allows_ephemeral {
                if let Some(chat_id) = source_chat_id {
                    let owner_in_chat = match feishu
                        .is_user_in_chat(&provider, chat_id, &prompt.owner_open_id)
                        .await
                    {
                        Ok(present) => Some(present),
                        Err(err) => {
                            debug!(
                                provider_id = %provider.id,
                                chat_id,
                                error = %err,
                                "is_user_in_chat unavailable; attempting ephemeral card with DM fallback"
                            );
                            None
                        }
                    };
                    if owner_in_chat != Some(false) {
                        let card = build_owner_approval_card(
                            &prompt,
                            &summary_md,
                            chat_id,
                            "group",
                            true,
                            provider.secret_ref.as_deref(),
                            now,
                        );
                        match feishu
                            .send_ephemeral_card(&provider, chat_id, &prompt.owner_open_id, card)
                            .await
                        {
                            Ok(res) => {
                                let _ = message_log_store.add(ImMessageLog {
                                    id: uuid_short(),
                                    provider_id: provider.id.clone(),
                                    direction: MessageDirection::Outbound,
                                    status: MessageStatus::Success,
                                    timestamp: now_ms(),
                                    target_id: Some(chat_id.to_string()),
                                    target_name: Some("Owner Ephemeral Approval".to_string()),
                                    message_id: res.message_id.clone(),
                                    msg_type: Some("ephemeral_interactive".to_string()),
                                    content_preview: Some(truncate_str(&summary_md, 200)),
                                    content: Some(summary_md.clone()),
                                    trigger: Some("owner_approval".to_string()),
                                    error: None,
                                    sender_open_id: Some(prompt.owner_open_id.clone()),
                                    event_id: Some(source_event.event_id.clone()),
                                    reaction_added: None,
                                });
                                return Ok(ApprovalDeliveryOutcome {
                                    card_message_id: res.message_id,
                                    card_is_ephemeral: true,
                                    delivered_via_dm: false,
                                    summary_markdown: summary_md,
                                });
                            }
                            Err(err) => {
                                info!(
                                    provider_id = %provider.id,
                                    chat_id,
                                    owner_open_id = %prompt.owner_open_id,
                                    error = %err,
                                    "ephemeral Owner approval card failed; falling back to Owner DM"
                                );
                            }
                        }
                    }
                }
            }

            // 2. Fallback: send approval card via Owner private DM (`open_id`).
            let dm_card = build_owner_approval_card(
                &prompt,
                &summary_md,
                "",
                "p2p",
                false,
                provider.secret_ref.as_deref(),
                now,
            );
            let dm_target = ImTarget {
                id: format!("__owner_approval_dm__:{}", prompt.approval_id),
                provider_id: provider.id.clone(),
                display_name: "Owner DM".to_string(),
                receive_id_type: "open_id".to_string(),
                receive_id: prompt.owner_open_id.clone(),
                default_msg_type: "interactive".to_string(),
                enabled: true,
                created_at: 0,
                updated_at: 0,
            };
            let send_res = client
                .send_card(&provider, &dm_target, dm_card, Default::default())
                .await
                .map_err(|err| format!("send Owner DM approval card failed: {err}"))?;

            let _ = message_log_store.add(ImMessageLog {
                id: uuid_short(),
                provider_id: provider.id.clone(),
                direction: MessageDirection::Outbound,
                status: MessageStatus::Success,
                timestamp: now_ms(),
                target_id: Some(prompt.owner_open_id.clone()),
                target_name: Some("Owner DM Approval".to_string()),
                message_id: send_res.message_id.clone(),
                msg_type: Some("interactive".to_string()),
                content_preview: Some(truncate_str(&summary_md, 200)),
                content: Some(summary_md.clone()),
                trigger: Some("owner_approval".to_string()),
                error: None,
                sender_open_id: Some(prompt.owner_open_id.clone()),
                event_id: Some(source_event.event_id.clone()),
                reaction_added: None,
            });

            // Post ONE lightweight non-sensitive notice in the source group/thread
            // (never leak host paths, commands, or secrets into the group).
            if is_group && !group_notice_sent.swap(true, Ordering::SeqCst) {
                send_agent_reply(
                    &client,
                    &provider,
                    &source_event,
                    NON_SENSITIVE_GROUP_DM_NOTICE,
                    &message_log_store,
                )
                .await;
            }

            Ok(ApprovalDeliveryOutcome {
                card_message_id: send_res.message_id,
                card_is_ephemeral: false,
                delivered_via_dm: true,
                summary_markdown: summary_md,
            })
        })
    }

    fn settle_approval_card(
        &self,
        settlement: OwnerApprovalCardSettlement,
    ) -> crate::im_gateway::owner_auth::coordinator::BoxFuture<'static, ()> {
        let client = self.client.clone();
        let provider = self.provider.clone();
        Box::pin(async move {
            apply_owner_approval_card_settlement(&client, &provider, &settlement).await;
        })
    }
}

pub(super) async fn apply_owner_approval_card_settlement(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    settlement: &OwnerApprovalCardSettlement,
) {
    let Some(feishu) = client.feishu() else {
        return;
    };
    if !settlement.card_is_ephemeral {
        if let Some(msg_id) = settlement
            .card_message_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let card = build_settled_owner_approval_card(
                settlement,
                "",
                "p2p",
                false,
                provider.secret_ref.as_deref(),
            );
            if let Err(err) = feishu.patch_card(provider, msg_id, card).await {
                warn!(
                    provider_id = %provider.id,
                    message_id = msg_id,
                    error = %err,
                    "failed to patch settled Owner DM approval card"
                );
            }
        }
        return;
    }

    // Ephemeral cards cannot be patched in place: delete the old ephemeral card
    // and, when a grant was created (so Owner needs Revoke / Stop buttons),
    // post a settled ephemeral card (falling back to DM if needed).
    if let Some(msg_id) = settlement
        .card_message_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        let _ = feishu.delete_ephemeral_card(provider, msg_id).await;
    }
    if settlement.grant_id.is_some() || settlement.include_stop_button {
        if let Some(chat_id) = settlement
            .source_chat_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let eph_card = build_settled_owner_approval_card(
                settlement,
                chat_id,
                "group",
                true,
                provider.secret_ref.as_deref(),
            );
            if feishu
                .send_ephemeral_card(provider, chat_id, &settlement.owner_open_id, eph_card)
                .await
                .is_ok()
            {
                return;
            }
        }
        let dm_card = build_settled_owner_approval_card(
            settlement,
            "",
            "p2p",
            false,
            provider.secret_ref.as_deref(),
        );
        let dm_target = ImTarget {
            id: format!("__owner_approval_settled__:{}", settlement.approval_id),
            provider_id: provider.id.clone(),
            display_name: "Owner DM".to_string(),
            receive_id_type: "open_id".to_string(),
            receive_id: settlement.owner_open_id.clone(),
            default_msg_type: "interactive".to_string(),
            enabled: true,
            created_at: 0,
            updated_at: 0,
        };
        let _ = client
            .send_card(provider, &dm_target, dm_card, Default::default())
            .await;
    }
}

/// Handle `/owner_approve`, `/owner_grant_revoke`, and `/owner_session_stop`
/// callbacks inside `event_loop.rs`.
///
/// Strictly enforces `operator_open_id == live provider.owner_open_id`.
pub(super) async fn handle_owner_approval_callback_command(
    command: OwnerApprovalCallbackCommand,
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    provider_store: &Arc<ImProviderStore>,
    event: &ImEvent,
    coordinator: Option<&Arc<OwnerApprovalCoordinator>>,
    message_log_store: &Arc<ImMessageLogStore>,
) {
    let latest_provider = provider_store
        .get(&provider.id)
        .unwrap_or_else(|| provider.clone());
    let expected_owner = latest_provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    let operator = event
        .source
        .user_id
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();

    if expected_owner.is_empty() || operator != expected_owner {
        warn!(
            provider_id = %provider.id,
            operator_open_id = %operator,
            owner_open_id = %expected_owner,
            "rejecting unauthorized Owner approval callback from non-owner"
        );
        return;
    }

    let Some(coordinator) = coordinator else {
        warn!(
            provider_id = %provider.id,
            "Owner approval callback received but coordinator is unavailable"
        );
        return;
    };

    match command {
        OwnerApprovalCallbackCommand::Approve {
            approval_id,
            decision,
        } => {
            let outcome = coordinator
                .resolve_approval(
                    &provider.id,
                    expected_owner,
                    operator,
                    &approval_id,
                    decision,
                )
                .await;
            match outcome {
                OwnerApprovalResolveOutcome::Resolved { settlement, .. } => {
                    apply_owner_approval_card_settlement(client, &latest_provider, &settlement)
                        .await;
                }
                OwnerApprovalResolveOutcome::CriticalAlwaysRejected => {
                    send_owner_dm_notice(
                        client,
                        &latest_provider,
                        expected_owner,
                        "⚠️ 高危敏感操作不允许授予多次或会话持续授权，请仅使用「允许本次」「跳过此步」或「拒绝并停止」。",
                        message_log_store,
                    )
                    .await;
                }
                OwnerApprovalResolveOutcome::NotFoundOrExpired => {
                    debug!(
                        provider_id = %provider.id,
                        approval_id,
                        "Owner approval callback ignored because approval is already resolved or expired"
                    );
                }
                OwnerApprovalResolveOutcome::UnauthorizedOperator => {
                    warn!(
                        provider_id = %provider.id,
                        operator_open_id = %operator,
                        "Owner approval resolution rejected unauthorized operator"
                    );
                }
            }
        }
        OwnerApprovalCallbackCommand::RevokeGrant { grant_id } => {
            match coordinator
                .grant_store()
                .revoke_grant(&provider.id, &grant_id)
            {
                Ok(true) => {
                    send_owner_dm_notice(
                        client,
                        &latest_provider,
                        expected_owner,
                        &format!("✅ 已立即撤销授权规则 `{grant_id}`。"),
                        message_log_store,
                    )
                    .await;
                }
                Ok(false) => {
                    send_owner_dm_notice(
                        client,
                        &latest_provider,
                        expected_owner,
                        &format!("ℹ️ 授权规则 `{grant_id}` 不存在或已被撤销。"),
                        message_log_store,
                    )
                    .await;
                }
                Err(err) => {
                    warn!(grant_id, error = %err, "failed to revoke Owner grant from card");
                }
            }
        }
        OwnerApprovalCallbackCommand::StopSession { approval_id } => {
            match coordinator
                .stop_session_for_approval(&provider.id, expected_owner, operator, &approval_id)
                .await
            {
                Ok(session_key) => {
                    send_owner_dm_notice(
                        client,
                        &latest_provider,
                        expected_owner,
                        &format!("🛑 已立即向会话 `{session_key}` 发送停止指令。"),
                        message_log_store,
                    )
                    .await;
                }
                Err(reason) => {
                    debug!(
                        approval_id,
                        reason, "stop_session_for_approval did not stop session"
                    );
                }
            }
        }
    }
}

async fn send_owner_dm_notice(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    owner_open_id: &str,
    text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
) {
    let target = ImTarget {
        id: "__owner_approval_notice__".to_string(),
        provider_id: provider.id.clone(),
        display_name: "Owner DM".to_string(),
        receive_id_type: "open_id".to_string(),
        receive_id: owner_open_id.to_string(),
        default_msg_type: "text".to_string(),
        enabled: true,
        created_at: 0,
        updated_at: 0,
    };
    let send_res = client.send_text(provider, &target, text).await;
    let (status, message_id, error) = match &send_res {
        Ok(r) => (MessageStatus::Success, r.message_id.clone(), None),
        Err(e) => (MessageStatus::Failed, None, Some(e.to_string())),
    };
    let _ = message_log_store.add(ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(owner_open_id.to_string()),
        target_name: Some("Owner DM".to_string()),
        message_id,
        msg_type: Some(outbound_log_msg_type(provider, "text")),
        content_preview: Some(truncate_str(text, 200)),
        content: Some(text.to_string()),
        trigger: Some("owner_approval".to_string()),
        error,
        sender_open_id: Some(owner_open_id.to_string()),
        event_id: None,
        reaction_added: None,
    });
}

/// Active guard keeping the per-turn bearer token, PreToolUse settings file,
/// and app-server approval handler alive for the duration of a non-owner turn.
pub(super) struct NonOwnerTurnEnforcement {
    _lease: TurnApprovalLease,
    temp_settings_path: Option<PathBuf>,
    pub(super) app_server_approval_handler: Option<AppServerApprovalHandler>,
}

impl Drop for NonOwnerTurnEnforcement {
    fn drop(&mut self) {
        if let Some(path) = self.temp_settings_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// When the verified Owner sends a normal (non-control) message in the same
/// chat/thread as an active or pending non-owner turn, promote the turn to
/// Owner-authorized and release any suspended approval cards.
///
/// Returns `true` when the message was a pure continue/confirmation ack on an
/// active session that released at least one pending approval — callers should
/// complete the inbound event immediately without queuing a duplicate turn.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_owner_in_thread_takeover_if_applicable(
    provider: &ImProviderConfig,
    provider_store: &Arc<ImProviderStore>,
    event: &ImEvent,
    session_key: &str,
    message_text: &str,
    session_is_active: bool,
    coordinator: Option<&Arc<OwnerApprovalCoordinator>>,
) -> bool {
    let latest_provider = provider_store
        .get(&provider.id)
        .unwrap_or_else(|| provider.clone());
    if latest_provider.provider_type != ImProviderType::Feishu
        || !latest_provider.owner_auth_enabled
    {
        return false;
    }
    if resolve_caller_role(&latest_provider, event.source.user_id.as_deref()) != CallerRole::Owner {
        return false;
    }
    if is_owner_control_command_blocking_takeover(message_text) {
        return false;
    }
    let Some(owner_open_id) = latest_provider
        .owner_open_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    else {
        return false;
    };
    let thread_scope_key = build_thread_scope_key(&latest_provider.id, event, session_key);

    let outcome = if let Some(coord) = coordinator {
        coord
            .promote_session_by_owner_message(
                &latest_provider.id,
                session_key,
                &thread_scope_key,
                owner_open_id,
            )
            .await
    } else {
        #[cfg(not(test))]
        if use_isolated_im_gateway_owner_auth() {
            crate::worker_runtime::im_gateway::promote_owner_approval_session(
                &latest_provider.id,
                session_key,
                &thread_scope_key,
                owner_open_id,
            )
            .await
            .unwrap_or_default()
        } else {
            Default::default()
        }
        #[cfg(test)]
        {
            Default::default()
        }
    };

    session_is_active && outcome.released_approvals > 0 && is_pure_owner_continue_ack(message_text)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_non_owner_turn_enforcement(
    request: &mut ExternalCliRunRequest,
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    session_key: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    agent_session_manager: &Arc<ImAgentSessionManager>,
    owner_approval: Option<&Arc<OwnerApprovalCoordinator>>,
    proxy_port: Option<u16>,
) -> Option<NonOwnerTurnEnforcement> {
    if !requires_owner_authorization_gate(provider, event) {
        // Defense-in-depth (Scenario B): ensure zero non-owner approval env vars
        // or PreToolUse hook settings ever leak into an Owner turn.
        request.adapter_config.env.remove(OWNER_APPROVAL_URL_ENV);
        request.adapter_config.env.remove(OWNER_APPROVAL_TOKEN_ENV);
        request
            .adapter_config
            .env
            .remove(OWNER_APPROVAL_TURN_ID_ENV);
        request
            .adapter_config
            .extra
            .remove("bifrostOwnerApprovalSettingsFile");
        return None;
    }

    let transport = crate::im_gateway::external_cli::resolved_transport_for_request(request).ok();

    let Some(coordinator) = owner_approval else {
        // Fail closed when coordinator is absent on a gated non-owner turn.
        request.adapter_config.danger_full_access = Some(false);
        request.adapter_config.sandbox = Some("read-only".to_string());
        return None;
    };

    let turn_id = format!("turn_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let requester_open_id = event
        .source
        .user_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("unknown")
        .to_string();
    // A delivery destination is not an approval scope. Never inherit conversation
    // grants or an automatic takeover from an unrelated Owner message.
    let (approval_session, thread_scope_key) = if event.source.user_id.is_none()
        && provider.is_manager_mode()
        && crate::im_gateway::external_cli::managed_instructions::enabled(request)
    {
        (turn_id.clone(), turn_id.clone())
    } else {
        (
            session_key.to_owned(),
            build_thread_scope_key(&provider.id, event, session_key),
        )
    };

    let deliverer = Arc::new(FeishuOwnerApprovalDeliverer::new(
        client.clone(),
        provider.clone(),
        event.clone(),
        Arc::clone(message_log_store),
    ));

    let stop_mgr = Arc::clone(agent_session_manager);
    let stop_session_key = session_key.to_string();
    let stop_callback: crate::im_gateway::owner_auth::coordinator::TurnStopCallback =
        Arc::new(move || {
            let mgr = Arc::clone(&stop_mgr);
            let sk = stop_session_key.clone();
            Box::pin(async move {
                if let Err(err) = request_agent_stop(&mgr, &sk).await {
                    warn!(session_key = %sk, error = %err, "Owner DenyAndStop stop request failed");
                }
            })
        });

    let workspace_roots = if !request.allow_work_dirs.is_empty() {
        request.allow_work_dirs.clone()
    } else {
        request
            .work_dir
            .as_ref()
            .map(|p| vec![p.display().to_string()])
            .unwrap_or_default()
    };

    let turn_ctx = ActiveTurnApprovalContext {
        turn_id: turn_id.clone(),
        provider_id: provider.id.clone(),
        owner_open_id: provider.owner_open_id.clone(),
        requester_open_id,
        requester_name: event.source.user_name.clone(),
        source_chat_id: event.source.chat_id.clone(),
        source_chat_type: event.source.chat_type.clone(),
        source_thread_id: event
            .message
            .as_ref()
            .and_then(|m| m.thread_id.clone().or_else(|| m.root_id.clone())),
        source_message_id: event.source.message_id.clone(),
        session_key: approval_session,
        thread_scope_key,
        workspace_roots: workspace_roots.clone(),
        deliverer,
        stop_callback,
        owner_takeover_authorized: Arc::new(AtomicBool::new(false)),
    };

    let lease = coordinator.register_turn(turn_ctx.clone());

    // Pass ephemeral per-turn bearer token ONLY to non-owner runner child env.
    request
        .adapter_config
        .env
        .insert(OWNER_APPROVAL_TURN_ID_ENV.to_string(), turn_id);
    request.adapter_config.env.insert(
        OWNER_APPROVAL_TOKEN_ENV.to_string(),
        lease.bearer_token().to_string(),
    );
    if let Some(port) = proxy_port {
        request.adapter_config.env.insert(
            OWNER_APPROVAL_URL_ENV.to_string(),
            format!(
                "http://127.0.0.1:{port}/_bifrost/api/im-gateway/internal/owner-approval/check"
            ),
        );
    }

    let mut temp_settings_path = None;
    let mut app_server_approval_handler: Option<AppServerApprovalHandler> = None;

    match transport {
        Some(ExternalCliTransport::AppServer) => {
            request.adapter_config.danger_full_access = Some(false);
            request.adapter_config.approval_policy = Some("untrusted".to_string());
            if request.adapter == TRAEX_ADAPTER {
                request.adapter_config.permission_mode = Some("default".to_string());
            }
            let coord = Arc::clone(coordinator);
            let ctx = turn_ctx;
            let roots = workspace_roots;
            app_server_approval_handler = Some(Arc::new(move |req: AppServerApprovalRequest| {
                let coord = Arc::clone(&coord);
                let ctx = ctx.clone();
                let roots = roots.clone();
                Box::pin(async move {
                    let res = coord
                        .evaluate_and_wait(&ctx, req.into_classification_input(roots))
                        .await;
                    if res.allowed {
                        AppServerApprovalDecision::Accept
                    } else if res.stop_turn {
                        AppServerApprovalDecision::DeclineAndStop
                    } else if res.skipped || res.decision == "skip" {
                        AppServerApprovalDecision::Skip
                    } else {
                        AppServerApprovalDecision::Decline
                    }
                })
            }));
        }
        Some(ExternalCliTransport::StreamJson) => {
            request.adapter_config.danger_full_access = Some(false);
            request.adapter_config.permission_mode = Some("default".to_string());
            if request.adapter == CLAUDE_CODE_ADAPTER {
                if let Some(path) = write_claude_pretooluse_hook_settings_file() {
                    request.adapter_config.extra.insert(
                        "bifrostOwnerApprovalSettingsFile".to_string(),
                        Value::String(path.display().to_string()),
                    );
                    temp_settings_path = Some(path);
                }
            }
        }
        _ => {
            // Unsupported/legacy runner fallback: downgrade sandbox to read-only so
            // non-owner turns cannot silently mutate host state.
            request.adapter_config.danger_full_access = Some(false);
            request.adapter_config.sandbox = Some("read-only".to_string());
            if request.adapter == CLAUDE_CODE_ADAPTER {
                if let Some(path) = write_claude_pretooluse_hook_settings_file() {
                    request.adapter_config.extra.insert(
                        "bifrostOwnerApprovalSettingsFile".to_string(),
                        Value::String(path.display().to_string()),
                    );
                    temp_settings_path = Some(path);
                }
            }
        }
    }

    Some(NonOwnerTurnEnforcement {
        _lease: lease,
        temp_settings_path,
        app_server_approval_handler,
    })
}

fn write_claude_pretooluse_hook_settings_file() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let hook_cmd = format!(
        "'{}' im owner-approval-hook",
        exe.display().to_string().replace('\'', "'\\''")
    );
    let settings = json!({
        "hooks": {
            "PreToolUse": [
                {
                    "matcher": ".*",
                    "hooks": [
                        {
                            "type": "command",
                            "command": hook_cmd,
                            "timeout": CLAUDE_PRETOOLUSE_HOOK_TIMEOUT_SECS
                        }
                    ]
                }
            ]
        }
    });
    let dir = std::env::temp_dir().join("bifrost-owner-hooks");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("pretooluse-{}.json", uuid::Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec(&settings).ok()?;
    std::fs::write(&path, bytes).ok()?;
    Some(path)
}

// ---------------------------------------------------------------------------
// Admin HTTP API: /providers/:id/owner-grants & /internal/owner-approval/check
// ---------------------------------------------------------------------------

pub(super) async fn handle_provider_owner_grants(
    req: Request<Incoming>,
    service: &ImGatewayService,
    provider_id: &str,
    grant_id: Option<&str>,
) -> Response<BoxBody> {
    if service.provider_store.get(provider_id).is_none() {
        return error_response(StatusCode::NOT_FOUND, "Provider not found");
    }

    match (req.method().clone(), grant_id) {
        (Method::GET, None) => {
            #[cfg(not(test))]
            if use_isolated_im_gateway_owner_auth() {
                if let Ok(value) =
                    crate::worker_runtime::im_gateway::list_owner_grants(provider_id).await
                {
                    return json_response(&value);
                }
            }
            match service.owner_grant_store.list_for_provider(provider_id) {
                Ok(grants) => json_response(&grants),
                Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
            }
        }
        (Method::DELETE, Some(gid)) => {
            #[cfg(not(test))]
            if use_isolated_im_gateway_owner_auth() {
                if let Ok(value) =
                    crate::worker_runtime::im_gateway::revoke_owner_grant(provider_id, gid).await
                {
                    return json_response(&value);
                }
            }
            match service.owner_grant_store.revoke_grant(provider_id, gid) {
                Ok(true) => json_response(&json!({ "success": true, "grant_id": gid })),
                Ok(false) => error_response(StatusCode::NOT_FOUND, "Owner grant not found"),
                Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
            }
        }
        (Method::DELETE, None) => {
            #[cfg(not(test))]
            if use_isolated_im_gateway_owner_auth() {
                if let Ok(value) =
                    crate::worker_runtime::im_gateway::clear_owner_grants(provider_id).await
                {
                    return json_response(&value);
                }
            }
            match service.owner_grant_store.clear_provider_grants(provider_id) {
                Ok(removed) => json_response(&json!({ "success": true, "removed": removed })),
                Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()),
            }
        }
        _ => method_not_allowed(),
    }
}

#[cfg(not(test))]
fn use_isolated_im_gateway_owner_auth() -> bool {
    crate::worker_runtime::worker_execution_enabled(crate::worker_runtime::WorkerKind::ImGateway)
        && !crate::worker_runtime::im_gateway::is_im_gateway_worker_process()
}

pub(super) async fn handle_internal_owner_approval_check(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    if req.method() != Method::POST {
        return method_not_allowed();
    }
    let Some(token) = req
        .headers()
        .get(hyper::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
    else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Missing or invalid Bearer token for internal owner approval check",
        );
    };

    let input: ActionClassificationInput = match read_body_json(req).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    #[cfg(not(test))]
    if use_isolated_im_gateway_owner_auth() {
        match crate::worker_runtime::im_gateway::check_owner_approval(&token, &input).await {
            Ok((status, value)) => {
                let code = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
                return json_response_with_status(code, &value);
            }
            Err(err) => {
                warn!(error = %err, "isolated IM gateway owner approval check failed; failing closed");
                return error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!("Owner approval worker check failed: {err}"),
                );
            }
        }
    }

    evaluate_internal_owner_approval_check_local(service, &token, input).await
}

pub(crate) async fn evaluate_internal_owner_approval_check_local(
    service: &ImGatewayService,
    bearer_token: &str,
    input: ActionClassificationInput,
) -> Response<BoxBody> {
    let Some(turn_ctx) = service
        .owner_approval_coordinator
        .authenticate_token(bearer_token)
    else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "Invalid or expired Owner approval turn token",
        );
    };

    let result: ApprovalCheckResponse = service
        .owner_approval_coordinator
        .evaluate_and_wait(&turn_ctx, input)
        .await;
    json_response(&result)
}
