//! The only bridge from a private Manager selection to an outbound reply.
//! Never interpret plugin output as a file, URL, tool, recipient or callback.
use super::*;
use crate::im_gateway::view_preview::{plugin_view, PluginView};
use crate::plugins::access::Lease;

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
    let Some(user) = event
        .source
        .user_id
        .clone()
        .filter(|s| !s.trim().is_empty())
    else {
        return AgentReplyReceipt::default();
    };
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
        return AgentReplyReceipt::default();
    }
    let Some(target) =
        build_agent_reply_target(provider, event, "__plugin_reply__", "插件报表", "text")
    else {
        return AgentReplyReceipt::default();
    };
    if (target.receive_id_type == "open_id" && target.receive_id != user)
        || crate::im_gateway::feishu::parse_feishu_doc_comment_target(&target.receive_id).is_some()
    {
        return AgentReplyReceipt::default();
    }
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
