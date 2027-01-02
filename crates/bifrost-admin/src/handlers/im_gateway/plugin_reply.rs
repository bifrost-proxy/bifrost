//! The only bridge from a private Manager selection to an outbound reply.
//! Never interpret plugin output as a file, URL, tool, recipient or callback.
use super::*;
use crate::im_gateway::view_preview::{plugin_view, PluginView};
use crate::plugins::access::Lease;

use crate::im_gateway::feishu::card_action::{
    build_feishu_signed_button_value, plugin_decision, plugin_proposal_decision,
    FeishuChoiceCardBinding,
};
use crate::plugins::access::channel::{self, Intent, Outcome};
use crate::plugins::proposal::{self, ChannelDecision};

enum SelectedKind {
    View(String),
    Proposal(String),
}

pub(super) struct Selected {
    lease: Lease,
    kind: SelectedKind,
}

impl Selected {
    pub(super) fn take(
        lease: &mut Option<Lease>,
        response: &mut String,
        responses: &mut Vec<String>,
    ) -> Option<Self> {
        let reference = response.trim();
        if responses.len() > 1 || responses.first().is_some_and(|s| s.trim() != reference) {
            return None;
        }
        if let Some(id) = reference
            .strip_prefix("[[bifrost-view:")
            .and_then(|s| s.strip_suffix("]]"))
        {
            if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let selected = Self {
                lease: lease.take()?,
                kind: SelectedKind::View(reference.into()),
            };
            *response = "已请求查看插件报表。".into();
            responses.clear();
            return Some(selected);
        }
        if let Some(id) = reference
            .strip_prefix("[[bifrost-confirm:")
            .and_then(|s| s.strip_suffix("]]"))
        {
            if !proposal::is_proposal_id(id) {
                return None;
            }
            let selected = Self {
                lease: lease.take()?,
                kind: SelectedKind::Proposal(id.into()),
            };
            *response = "已生成待确认写操作提案。".into();
            responses.clear();
            return Some(selected);
        }
        None
    }
}
pub(super) async fn send(
    selected: Selected,
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    session: &str,
    logs: &Arc<ImMessageLogStore>,
) -> AgentReplyReceipt {
    let Some((user, target)) = peer(client, provider, event) else {
        return AgentReplyReceipt::default();
    };
    let provider_id = provider.id.clone();
    let session = session.to_owned();
    let caps = client.channel_capabilities(provider);
    let feishu = provider.provider_type == ImProviderType::Feishu;
    match selected.kind {
        SelectedKind::View(reference) => {
            let rendered = tokio::task::spawn_blocking(move || {
                selected
                    .lease
                    .render_reply(&provider_id, &user, &session, &reference, |tree| {
                        let permit = if feishu {
                            None
                        } else {
                            view_preview::RENDERS.try_acquire().ok()
                        };
                        plugin_view(tree, &caps, permit.is_some())
                    })
            })
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| PluginView::Report {
                text: "报表已变化或访问权限已失效，请重新查询。".into(),
                png: None,
            });
            deliver(rendered, client, provider, event, target, logs).await
        }
        SelectedKind::Proposal(proposal_id) => {
            let data_dir = selected.lease.data_dir().to_path_buf();
            let user_for_lease = user.clone();
            let id_for_lease = proposal_id.clone();
            let rendered_prompt = tokio::task::spawn_blocking(move || {
                selected.lease.render_proposal(
                    &provider_id,
                    &user_for_lease,
                    &session,
                    &id_for_lease,
                    !feishu,
                )
            })
            .await
            .ok()
            .flatten();
            let (view, track_delivery) = match rendered_prompt {
                Some(p) => {
                    let chat = event
                        .source
                        .chat_id
                        .clone()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_default();
                    let view = proposal_prompt(&p, provider, user, chat);
                    let active = matches!(view, PluginView::Card(_))
                        || provider.provider_type == ImProviderType::Weixin;
                    (view, active.then_some(p.id))
                }
                None => (
                    plain("提案已失效或访问权限已变化，请重新发起。".into()),
                    None,
                ),
            };
            let receipt = deliver(view, client, provider, event, target, logs).await;
            if let (Some(id), Some(message_id)) = (track_delivery, receipt.message_id.clone()) {
                let _ = tokio::task::spawn_blocking(move || {
                    proposal::mark_delivered(&data_dir, &id, &message_id)
                })
                .await;
            }
            receipt
        }
    }
}

fn peer(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> Option<(String, crate::im_gateway::types::ImTarget)> {
    let user = event
        .source
        .user_id
        .clone()
        .filter(|s| !s.trim().is_empty())?;
    if provider.id != event.provider_id
        || provider.provider_type != event.provider_type
        || event.source.chat_type.as_deref() != Some("p2p")
        || is_feishu_doc_comment_event(event)
        || !matches!(
            (client, &provider.provider_type),
            (ImProviderClient::Feishu(_), ImProviderType::Feishu)
                | (ImProviderClient::Weixin(_), ImProviderType::Weixin)
        )
    {
        return None;
    }
    let target = build_agent_reply_target(provider, event, "__plugin_reply__", "插件报表", "text")?;
    if (target.receive_id_type == "open_id" && target.receive_id != user)
        || crate::im_gateway::feishu::parse_feishu_doc_comment_target(&target.receive_id).is_some()
    {
        return None;
    }
    Some((user, target))
}
async fn deliver(
    rendered: PluginView,
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    target: crate::im_gateway::types::ImTarget,
    logs: &Arc<ImMessageLogStore>,
) -> AgentReplyReceipt {
    let id = uuid::Uuid::new_v4().to_string();
    let (kind, result) = match (client, rendered) {
        (ImProviderClient::Weixin(wx), PluginView::Report { text, png }) => {
            wx.send_plugin_view(provider, &target, &id, &text, png)
                .await
        }
        (ImProviderClient::Feishu(_), view) => {
            // The general send_text path wraps text in a Markdown card. Keep
            // fallback values literal and log the actual wire message type.
            let (kind, content) = match view {
                PluginView::Card(card) => ("interactive", card),
                PluginView::Report { text, .. } => ("text", literal_report(text)),
            };
            let opts = crate::im_gateway::types::SendOptions {
                uuid: Some(id),
                msg_type: kind.into(),
            };
            (
                kind,
                client
                    .send_native_card(provider, &target, content, opts)
                    .await,
            )
        }
        _ => return AgentReplyReceipt::default(),
    };
    let (status, receipt, error) = match result {
        Ok(r) => (
            MessageStatus::Success,
            AgentReplyReceipt {
                message_id: r.message_id,
                thread_id: r.thread_id,
            },
            None,
        ),
        Err(e) => (
            MessageStatus::from_error(&e),
            AgentReplyReceipt::default(),
            Some("插件报表未确认送达".into()),
        ),
    };
    let _ = logs.add(ImMessageLog {
        id: uuid_short(),
        provider_id: provider.id.clone(),
        direction: MessageDirection::Outbound,
        status,
        timestamp: now_ms(),
        target_id: Some(target.receive_id),
        target_name: Some(target.display_name),
        message_id: receipt.message_id.clone(),
        msg_type: Some(kind.into()),
        content_preview: Some("插件报表".into()),
        content: None,
        trigger: Some("agent".into()),
        error,
        sender_open_id: None,
        event_id: Some(event.event_id.clone()),
        reaction_added: None,
    });
    receipt
}

fn literal_report(text: String) -> serde_json::Value {
    let content = serde_json::json!({"text":text});
    if content.to_string().len() > 24 * 1024 {
        serde_json::json!({"text":"报表超出消息长度，请在应用中查看。"})
    } else {
        content
    }
}

pub(super) async fn notice(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    logs: &Arc<ImMessageLogStore>,
    text: String,
) {
    if let Some((_, target)) = peer(client, provider, event) {
        deliver(plain(text), client, provider, event, target, logs).await;
    }
}

fn plain(text: String) -> PluginView {
    PluginView::Report { text, png: None }
}

fn prompt(
    offer: &channel::Offer,
    provider: &ImProviderConfig,
    user: String,
    chat: String,
) -> PluginView {
    if provider.provider_type == ImProviderType::Weixin {
        let options = offer
            .options
            .iter()
            .map(|(label, key)| format!("「{label} {key}」"))
            .collect::<Vec<_>>()
            .join(" 或 ");
        return plain(format!("{}\n请在 5 分钟内单独回复{options}。", offer.text));
    }
    let Some(secret) = provider
        .secret_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return plain("暂时无法签发确认卡，请在应用中处理。".into());
    };
    let binding = FeishuChoiceCardBinding {
        provider_id: provider.id.clone(),
        chat_id: chat,
        chat_type: "p2p".into(),
        user_id: user,
    };
    use serde_json::json;
    let mut elements = vec![
        json!({"tag":"div","text":{"tag":"plain_text","content":format!("{}\n请在 5 分钟内确认。",offer.text)}}),
    ];
    for (label, key) in &offer.options {
        let value = build_feishu_signed_button_value(
            &binding,
            &format!("/plugin_decide {key}"),
            offer.expires as u64 * 1000,
            false,
            Some(label.as_str()),
            Some(secret),
        );
        elements.push(json!({"tag":"button","text":{"tag":"plain_text","content":label},"behaviors":[{"type":"callback","value":value}]}));
    }
    PluginView::Card(json!({"schema":"2.0","body":{"elements":elements}}))
}

fn proposal_prompt(
    proposal: &proposal::ProposalPrompt,
    provider: &ImProviderConfig,
    user: String,
    chat: String,
) -> PluginView {
    if provider.provider_type == ImProviderType::Weixin {
        let Some(code) = proposal.confirm_code.as_deref() else {
            return plain("暂时无法生成确认口令，请重新发起。".into());
        };
        return plain(format!(
            "{}\n请在有效期内单独回复「确认执行 {code}」或「取消 {code}」。",
            proposal.text
        ));
    }
    let Some(secret) = provider
        .secret_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return plain("暂时无法签发确认卡，请在应用中处理。".into());
    };
    if chat.is_empty() {
        return plain("暂时无法签发确认卡，请在应用中处理。".into());
    }
    let binding = FeishuChoiceCardBinding {
        provider_id: provider.id.clone(),
        chat_id: chat,
        chat_type: "p2p".into(),
        user_id: user,
    };
    use serde_json::json;
    let expires_ms = proposal.expires_at.max(0) as u64 * 1000;
    let confirm_value = build_feishu_signed_button_value(
        &binding,
        &format!("/plugin_confirm {}", proposal.id),
        expires_ms,
        false,
        Some("确认执行"),
        Some(secret),
    );
    let cancel_value = build_feishu_signed_button_value(
        &binding,
        &format!("/plugin_cancel {}", proposal.id),
        expires_ms,
        false,
        Some("取消"),
        Some(secret),
    );
    let elements = vec![
        json!({"tag":"div","text":{"tag":"plain_text","content":format!("{}\n请核对参数后在有效期内确认。", proposal.text)}}),
        json!({"tag":"button","type":"primary","text":{"tag":"plain_text","content":"确认执行"},"behaviors":[{"type":"callback","value":confirm_value}]}),
        json!({"tag":"button","type":"default","text":{"tag":"plain_text","content":"取消"},"behaviors":[{"type":"callback","value":cancel_value}]}),
    ];
    PluginView::Card(json!({"schema":"2.0","body":{"elements":elements}}))
}

pub(super) async fn handle_private(
    dir: &std::path::Path,
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    session: &str,
    logs: &Arc<ImMessageLogStore>,
) -> bool {
    let (Some(msg), Some(chat)) = (
        &event.message,
        event.source.chat_id.as_ref().filter(|s| !s.is_empty()),
    ) else {
        return false;
    };
    if !provider.is_manager_mode()
        || event.event_type != "message.receive"
        || event.event_id.is_empty()
        || event.source.sender_type.as_deref() != Some("user")
        || session.is_empty()
    {
        return false;
    }
    let Some((user, target)) = peer(client, provider, event) else {
        return false;
    };
    if msg.text.starts_with("/plugin_confirm ") || msg.text.starts_with("/plugin_cancel ") {
        if provider.provider_type != ImProviderType::Feishu {
            return true;
        }
        let Some((confirm, proposal_id)) =
            plugin_proposal_decision(event, provider.secret_ref.as_deref(), now_ms())
        else {
            return true;
        };
        let Some(parent) = msg.parent_id.as_ref().filter(|s| !s.is_empty()) else {
            return true;
        };
        if msg.root_id.is_some()
            || msg.reply_to.is_some()
            || msg.thread_id.is_some()
            || msg.doc_comment.is_some()
            || !msg.images.is_empty()
            || !msg.files.is_empty()
            || !msg.mentions.is_empty()
        {
            return true;
        }
        let dir_owned = dir.to_path_buf();
        let provider_id = provider.id.clone();
        let user_owned = user.clone();
        let session_owned = session.to_owned();
        let message_id = parent.clone();
        let reply = tokio::task::spawn_blocking(move || {
            proposal::decide_from_channel(
                &dir_owned,
                &provider_id,
                &user_owned,
                &session_owned,
                ChannelDecision::Card {
                    proposal_id,
                    confirm,
                    message_id,
                },
            )
        })
        .await
        .unwrap_or_else(|_| "未能确认操作，请稍后重试。".into());
        deliver(plain(reply), client, provider, event, target, logs).await;
        return true;
    }
    if let Some((confirm, code)) = proposal::parse_text_decision(&msg.text) {
        let is_proposal_code = proposal::matches_text_code(dir, &code);
        let matches_legacy_channel = !is_proposal_code && channel::parse(dir, &msg.text).is_some();
        if !matches_legacy_channel {
            if msg.parent_id.is_some()
                || !matches!(msg.raw_type.as_deref(), Some("text" | "1"))
                || event.source.message_id.as_deref().is_none_or(str::is_empty)
                || provider.provider_type != ImProviderType::Weixin
                || msg.root_id.is_some()
                || msg.reply_to.is_some()
                || msg.thread_id.is_some()
                || msg.doc_comment.is_some()
                || !msg.images.is_empty()
                || !msg.files.is_empty()
                || !msg.mentions.is_empty()
            {
                return true;
            }
            let dir_owned = dir.to_path_buf();
            let provider_id = provider.id.clone();
            let user_owned = user.clone();
            let session_owned = session.to_owned();
            let reply = tokio::task::spawn_blocking(move || {
                proposal::decide_from_channel(
                    &dir_owned,
                    &provider_id,
                    &user_owned,
                    &session_owned,
                    ChannelDecision::TextCode { code, confirm },
                )
            })
            .await
            .unwrap_or_else(|_| "未能确认操作，请稍后重试。".into());
            deliver(plain(reply), client, provider, event, target, logs).await;
            return true;
        }
    }
    let mut card = None;
    let intent = if msg.text.starts_with("/plugin_decide ") {
        if provider.provider_type != ImProviderType::Feishu {
            return true;
        }
        let Some(key) = plugin_decision(event, provider.secret_ref.as_deref(), now_ms()) else {
            return true;
        };
        let Some(parent) = msg.parent_id.as_ref().filter(|s| !s.is_empty()) else {
            return true;
        };
        card = Some(parent.clone());
        Intent::Decide(String::new(), key)
    } else {
        let Some(intent) = channel::parse(dir, &msg.text) else {
            return false;
        };
        if msg.parent_id.is_some()
            || !matches!(msg.raw_type.as_deref(), Some("text" | "1"))
            || event.source.message_id.as_deref().is_none_or(str::is_empty)
            || (matches!(intent, Intent::Decide(..))
                && provider.provider_type != ImProviderType::Weixin)
        {
            return true;
        }
        intent
    };
    if msg.root_id.is_some()
        || msg.reply_to.is_some()
        || msg.thread_id.is_some()
        || msg.doc_comment.is_some()
        || !msg.images.is_empty()
        || !msg.files.is_empty()
        || !msg.mentions.is_empty()
    {
        return true;
    }
    let turn = channel::Turn {
        dir: dir.into(),
        provider: provider.id.clone(),
        member: user.clone(),
        session: session.into(),
        chat: chat.clone(),
        event: event.event_id.clone(),
        card,
    };
    let outcome = tokio::task::spawn_blocking(move || turn.run(intent)).await;
    let (view, offer) = match outcome {
        Ok(Outcome::Report(lease, reference)) => {
            send(
                Selected {
                    lease,
                    kind: SelectedKind::View(reference),
                },
                client,
                provider,
                event,
                session,
                logs,
            )
            .await;
            return true;
        }
        Ok(Outcome::Offer(offer)) => {
            let view = prompt(&offer, provider, user, chat.clone());
            let active = matches!(view, PluginView::Card(_))
                || provider.provider_type == ImProviderType::Weixin;
            (view, active.then_some(offer))
        }
        Ok(Outcome::Message(text)) => (plain(text), None),
        Err(_) => (plain("请先在应用中查询申请进度。".into()), None),
    };
    let receipt = deliver(view, client, provider, event, target, logs).await;
    if let (Some(offer), Some(message)) = (offer, receipt.message_id) {
        let _ = tokio::task::spawn_blocking(move || offer.delivered(&message)).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::literal_report;
    #[test]
    fn plugin_reply_literal_text_budget_includes_json_escaping() {
        let note = "**Reading** [book](chapter)\nBalance: 14";
        assert_eq!(
            literal_report(note.into()),
            serde_json::json!({"text":note})
        );
        let escaped = "\"".repeat(13 * 1024);
        assert_eq!(
            literal_report(escaped)["text"],
            "报表超出消息长度，请在应用中查看。"
        );
    }
}
