//! The only bridge from a private Manager selection to an outbound reply.
//! Never interpret plugin output as a file, URL, tool, recipient or callback.
use super::*;
use crate::im_gateway::view_preview::{plugin_view, PluginView};
use crate::plugins::access::Lease;

use crate::im_gateway::feishu::card_action::{
    build_feishu_signed_button_value, plugin_decision, FeishuChoiceCardBinding,
};
use crate::plugins::access::channel::{self, Intent, Outcome};

pub(super) struct Selected {
    lease: Lease,
    reference: String,
}

impl Selected {
    pub(super) fn take(
        lease: &mut Option<Lease>,
        response: &mut String,
        responses: &mut Vec<String>,
    ) -> Option<Self> {
        let reference = response.trim();
        let id = reference
            .strip_prefix("[[bifrost-view:")?
            .strip_suffix("]]")?;
        if id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
            || responses.len() > 1
            || responses.first().is_some_and(|s| s.trim() != reference)
        {
            return None;
        }
        let selected = Self {
            lease: lease.take()?,
            reference: reference.into(),
        };
        *response = "已请求查看插件报表。".into();
        responses.clear();
        Some(selected)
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
    let rendered = tokio::task::spawn_blocking(move || {
        selected
            .lease
            .render_reply(&provider_id, &user, &session, &selected.reference, |tree| {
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
                Selected { lease, reference },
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
