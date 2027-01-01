//! Public callback text. Mail contents and sender-provided labels never enter this projection.
use super::*;
use crate::im_gateway::{MailboxMessageKind, MailboxSenderKind};

pub(super) const REPLY_GUIDE: &str = "
For user notifications, lead with the task name, event and short verified result for each task in the user's language. Use publicEvent for mailbox updates. If details are unavailable, give only the known event and state. Never expose mailbox metadata, routing, IDs, labels, topics, private mail contents or credentials. Do not send a separate IM. Reply exactly NO_ACTION when no notification is needed.";

pub(super) fn title(raw: &str) -> String {
    let name = raw.trim();
    let lower = name.to_ascii_lowercase();
    if name.is_empty()
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        || [
            "wt_",
            "mail_",
            "workspace mailbox",
            "://",
            "token=",
            "password=",
            "secret=",
            "bearer ",
            "api_key=",
            "session_key",
            "private key",
            "](",
            "worker:",
            "[progress]",
            "@",
            "<",
            ">",
            "`",
            "「",
            "」",
        ]
        .iter()
        .any(|bad| lower.contains(bad))
        || crate::im_gateway::redact_peer_text(name) != name
    {
        return "后台任务".into();
    }
    format!("「{}」", truncate_chars(name, 80))
}

pub(super) fn status_text(status: ManagerTaskStatus) -> &'static str {
    match status {
        ManagerTaskStatus::Queued => "正在排队",
        ManagerTaskStatus::Running => "正在执行",
        ManagerTaskStatus::NeedsInput => "需要你确认",
        ManagerTaskStatus::Completed => "已完成",
        ManagerTaskStatus::Failed => "执行失败",
        ManagerTaskStatus::Stopped => "已停止",
        ManagerTaskStatus::Archived => "已归档",
    }
}

impl MailboxCallbackNotice {
    pub(super) fn public_event(&self) -> String {
        let (subject, state) = match &self.public_task {
            Some((name, status)) => (name.as_str(), format!("，目前{}", status_text(*status))),
            None if self.from_kind == MailboxSenderKind::Worker => ("后台任务", String::new()),
            None => ("协作会话", String::new()),
        };
        let event = match self.kind {
            MailboxMessageKind::Progress => "有新进展",
            MailboxMessageKind::Alert => "有告警，请及时检查",
            MailboxMessageKind::Handoff => "有交接事项待确认",
            MailboxMessageKind::Note => "有新提醒",
        };
        format!("{subject}{event}{state}。")
    }
}

// Called only after valid_batch, including the account and Worker binding checks.
// Rebuild on each attempt. Never cache a task name on a queued notification.
pub(super) fn public_notices(
    service: &ImGatewayService,
    provider: &ImProviderConfig,
    session: &str,
    mails: &[MailboxCallbackNotice],
) -> Vec<MailboxCallbackNotice> {
    mails
        .iter()
        .cloned()
        .map(|mut m| {
            m.public_task = None;
            if m.from_kind == MailboxSenderKind::Worker {
                if let Ok(Some(task)) = service.manager_store.get_task(&m.from_id) {
                    if task.provider_id == provider.id && task.parent_session_key == session {
                        let secret = provider
                            .secret_ref
                            .as_deref()
                            .into_iter()
                            .collect::<Vec<_>>();
                        let name = crate::im_gateway::owner_auth::redact_outbound_credentials(
                            &task.name, &secret,
                        );
                        let display = if name == task.name {
                            title(&name)
                        } else {
                            "后台任务".to_string()
                        };
                        m.public_task = Some((display, task.status));
                    }
                }
            }
            m
        })
        .collect()
}

pub(super) fn anchor_id<'a>(
    workers: &'a [WorkerCallbackNotice],
    mails: &'a [MailboxCallbackNotice],
) -> Option<&'a str> {
    if mails
        .iter()
        .any(|m| m.from_kind != MailboxSenderKind::Worker)
    {
        return None;
    }
    let mut ids = workers
        .iter()
        .map(|n| n.task_id.as_str())
        .chain(mails.iter().map(|m| m.from_id.as_str()));
    let first = ids.next()?;
    ids.all(|id| id == first).then_some(first)
}

pub(super) fn worker_fallback(notices: &[WorkerCallbackNotice]) -> String {
    notices
        .iter()
        .map(|notice| {
            let heading = format!("{}{}", title(&notice.name), status_text(notice.status));
            let detail = notice
                .error
                .as_deref()
                .or(notice.summary.as_deref())
                .or(notice.pending_question.as_deref())
                .map(str::trim)
                .filter(|v| !v.is_empty());
            match detail {
                Some(text) if text.contains('\n') => format!("{heading}。\n\n{text}"),
                Some(text) => format!("{heading}：{text}"),
                None => format!("{heading}。"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

// An authorized read during a callback does not authorize a verbatim forward.
// Reject copied fields, including old templates present in resumed conversations.
pub(super) fn copied_mail(text: &str, mails: &[MailboxCallbackNotice]) -> bool {
    if mails.is_empty() || text.eq_ignore_ascii_case("NO_ACTION") {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    [
        "workspace mailbox",
        "mailbox_notify",
        "mail_id",
        "[progress]",
        "worker:wt_",
        "授权邮箱",
    ]
    .iter()
    .any(|prefix| lower.contains(prefix))
        || crate::im_gateway::redact_peer_text(text) != text
        || mails.iter().any(|m| {
            let event = m.public_event();
            [
                Some(m.mail_id.as_str()),
                Some(m.from_id.as_str()),
                Some(m.body.as_str()),
                m.topic.as_deref(),
                m.from_label.as_deref(),
            ]
            .into_iter()
            .flatten()
            .map(str::trim)
            .any(|value| !value.is_empty() && text.contains(value) && !event.contains(value))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_notice_projection_never_trusts_label_or_payload() {
        let mut m = MailboxCallbackNotice {
            public_task: Some((title("图表导出"), ManagerTaskStatus::Running)),
            lease: None,
            mail_id: "mail_one".into(),
            from_id: "wt_one".into(),
            from_kind: MailboxSenderKind::Worker,
            from_label: Some("forged".into()),
            topic: Some("private-topic".into()),
            body: "private-body".into(),
            kind: MailboxMessageKind::Progress,
            hop_count: 0,
        };
        assert_eq!(m.public_event(), "「图表导出」有新进展，目前正在执行。");
        let update = codex_mailbox_update(&m);
        let prompt = format_mailbox_callback_prompt(std::slice::from_ref(&m));
        for text in [update, prompt] {
            assert!(text.contains(&m.public_event()));
            assert!(!text.contains("private-") && !text.contains("forged"));
        }
        let copies = |s| copied_mail(s, std::slice::from_ref(&m));
        for text in [
            "**Workspace Mailbox 通知**",
            "worker:wt_one",
            "mail_one",
            "forged",
            "private-topic",
            "private-body",
        ] {
            assert!(copies(text));
        }
        assert!(!copies("NO_ACTION"));
        assert!(!copies("图表导出有进展，任务仍在运行。"));
        for name in [
            "",
            "a\nb",
            "password=hidden",
            "worker:wt_test",
            "https://example.org",
            "\u{202e}spoof",
        ] {
            assert_eq!(title(name), "后台任务");
        }
        m.public_task = None;
        m.kind = MailboxMessageKind::Alert;
        assert_eq!(m.public_event(), "后台任务有告警，请及时检查。");
        m.kind = MailboxMessageKind::Handoff;
        assert_eq!(m.public_event(), "后台任务有交接事项待确认。");
    }
}
