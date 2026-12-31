use serde::{Deserialize, Serialize};

use super::types::{ImEvent, ImProviderConfig, ImProviderType};

const MAX_SCOPE_SEGMENT_CHARS: usize = 96;
const MAX_COMPACT_LABEL_CHARS: usize = 64;

/// Platform-agnostic conversation scope used to isolate concurrent Agent Manager
/// sessions sharing the same workspace directory and to label peer sessions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConversationScope {
    /// 1:1 direct conversation (Feishu P2P main chat, Weixin/WeChat DM).
    Direct {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_id: Option<String>,
    },
    /// Native thread conversation (Feishu P2P topic or Feishu group thread).
    Thread { chat_id: String, thread_id: String },
    /// Group conversation without a dedicated thread (Feishu pure group, Weixin/WeChat group).
    Group { chat_id: String },
    /// Document comment thread (Feishu Cloud Doc / Base comment).
    DocComment {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_type: Option<String>,
        doc_token: String,
        comment_id: String,
    },
    /// External webhook or automated event stream correlated by source and key.
    Event {
        source: String,
        correlation_key: String,
    },
    /// Local WebUI or CLI interactive session.
    Web { session_id: String },
}

impl ConversationScope {
    /// Normalize an inbound IM event into a platform-agnostic `ConversationScope`.
    ///
    /// Pass `auto_thread_root_id` when a Feishu group main-chat message will
    /// automatically create a thread around `message_id` (`group_reply_in_thread = true`).
    pub fn from_im_event(
        provider: &ImProviderConfig,
        event: &ImEvent,
        auto_thread_root_id: Option<&str>,
    ) -> Self {
        match provider.provider_type {
            ImProviderType::Webhook => {
                let source = sanitize_scope_segment(
                    non_empty(Some(event.event_type.as_str())).unwrap_or("webhook"),
                );
                let correlation = first_non_empty([
                    event.source.chat_id.as_deref(),
                    event
                        .message
                        .as_ref()
                        .and_then(|msg| msg.thread_id.as_deref()),
                    event.source.message_id.as_deref(),
                    non_empty(Some(event.event_id.as_str())),
                ])
                .map(sanitize_scope_segment)
                .unwrap_or_else(|| "default".to_string());
                Self::Event {
                    source,
                    correlation_key: correlation,
                }
            }
            ImProviderType::Weixin | ImProviderType::WeChat => {
                let is_group = event.source.chat_type.as_deref() == Some("group");
                if is_group {
                    if let Some(chat_id) = non_empty(event.source.chat_id.as_deref()) {
                        return Self::Group {
                            chat_id: sanitize_scope_segment(chat_id),
                        };
                    }
                }
                let user_id = first_non_empty([
                    event.source.user_id.as_deref(),
                    event.source.chat_id.as_deref(),
                    provider.owner_open_id.as_deref(),
                ])
                .map(sanitize_scope_segment);
                Self::Direct { user_id }
            }
            ImProviderType::Feishu => {
                if let Some(doc) = event
                    .message
                    .as_ref()
                    .and_then(|msg| msg.doc_comment.as_ref())
                {
                    let doc_token = non_empty(Some(doc.file_token.as_str()))
                        .map(sanitize_scope_segment)
                        .unwrap_or_else(|| "unknown".to_string());
                    let comment_id = non_empty(Some(doc.comment_id.as_str()))
                        .map(sanitize_scope_segment)
                        .unwrap_or_else(|| "unknown".to_string());
                    return Self::DocComment {
                        file_type: non_empty(Some(doc.file_type.as_str()))
                            .map(sanitize_scope_segment),
                        doc_token,
                        comment_id,
                    };
                }
                let thread_id = event
                    .message
                    .as_ref()
                    .and_then(|msg| non_empty(msg.thread_id.as_deref()));
                if let Some(thread_id) = thread_id {
                    let chat_id = first_non_empty([
                        event.source.chat_id.as_deref(),
                        event.source.user_id.as_deref(),
                        provider.owner_open_id.as_deref(),
                    ])
                    .map(sanitize_scope_segment)
                    .unwrap_or_else(|| "p2p".to_string());
                    return Self::Thread {
                        chat_id,
                        thread_id: sanitize_scope_segment(thread_id),
                    };
                }
                if event.source.chat_type.as_deref() == Some("group") {
                    let chat_id = non_empty(event.source.chat_id.as_deref())
                        .map(sanitize_scope_segment)
                        .unwrap_or_else(|| "unknown".to_string());
                    if let Some(root_id) = non_empty(auto_thread_root_id) {
                        return Self::Thread {
                            chat_id,
                            thread_id: format!("root:{}", sanitize_scope_segment(root_id)),
                        };
                    }
                    return Self::Group { chat_id };
                }
                let user_id = first_non_empty([
                    event.source.user_id.as_deref(),
                    event.source.chat_id.as_deref(),
                    provider.owner_open_id.as_deref(),
                ])
                .map(sanitize_scope_segment);
                Self::Direct { user_id }
            }
        }
    }

    /// Construct a `ConversationScope` for a WebUI or CLI interactive session.
    pub fn from_web_session(session_id: &str) -> Self {
        let cleaned = non_empty(Some(session_id))
            .map(sanitize_scope_segment)
            .unwrap_or_else(|| "default".to_string());
        Self::Web {
            session_id: cleaned,
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Direct { .. } => "direct",
            Self::Thread { .. } => "thread",
            Self::Group { .. } => "group",
            Self::DocComment { .. } => "doc_comment",
            Self::Event { .. } => "event",
            Self::Web { .. } => "web",
        }
    }

    /// Concise single-line label suitable for bounded Peer Sessions summaries.
    pub fn compact_label(&self) -> String {
        let raw = match self {
            Self::Direct { user_id: Some(uid) } => format!("direct:{uid}"),
            Self::Direct { user_id: None } => "direct".to_string(),
            Self::Thread { thread_id, .. } => format!("thread:{thread_id}"),
            Self::Group { chat_id } => format!("group:{chat_id}"),
            Self::DocComment {
                doc_token,
                comment_id,
                ..
            } => format!("doc:{doc_token}#{comment_id}"),
            Self::Event {
                source,
                correlation_key,
            } => format!("event:{source}:{correlation_key}"),
            Self::Web { session_id } => format!("web:{session_id}"),
        };
        truncate_chars(&raw, MAX_COMPACT_LABEL_CHARS)
    }

    /// Derive the deterministic Manager `session_key` for this scope in `per_conversation` mode.
    pub fn to_manager_session_key(
        &self,
        provider: &ImProviderConfig,
        event_chat_type: Option<&str>,
    ) -> String {
        let pid = provider.id.trim();
        match self {
            Self::Direct { user_id } => {
                // Weixin/WeChat DMs keep strict per-user session isolation so context_token
                // bindings can never collide or cross sessions.
                let effective_user = match provider.provider_type {
                    ImProviderType::Weixin | ImProviderType::WeChat => {
                        user_id.as_deref().or(provider.owner_open_id.as_deref())
                    }
                    ImProviderType::Feishu => {
                        let owner = non_empty(provider.owner_open_id.as_deref());
                        match (owner, user_id.as_deref()) {
                            (Some(owner_id), Some(uid)) if uid == owner_id => Some(owner_id),
                            (_, Some(uid)) => Some(uid),
                            (Some(owner_id), None) => Some(owner_id),
                            (None, None) => None,
                        }
                    }
                    ImProviderType::Webhook => {
                        user_id.as_deref().or(provider.owner_open_id.as_deref())
                    }
                };
                match non_empty(effective_user) {
                    Some(uid) => format!("{pid}:{uid}"),
                    None => pid.to_string(),
                }
            }
            Self::Thread { chat_id, thread_id } => {
                if event_chat_type == Some("group") {
                    format!("im:{pid}:group:{chat_id}:thread:{thread_id}")
                } else {
                    format!("im:{pid}:p2p:{chat_id}:thread:{thread_id}")
                }
            }
            Self::Group { chat_id } => format!("im:{pid}:group:{chat_id}"),
            Self::DocComment {
                doc_token,
                comment_id,
                ..
            } => format!("im:{pid}:doc:{doc_token}:{comment_id}"),
            Self::Event {
                source,
                correlation_key,
            } => format!("im:{pid}:event:{source}:{correlation_key}"),
            Self::Web { session_id } => {
                if session_id.starts_with("web:") {
                    session_id.clone()
                } else {
                    format!("web:{session_id}")
                }
            }
        }
    }

    /// Infer a `ConversationScope` from any persisted `session_key`.
    pub fn infer_from_session_key(
        session_key: &str,
        provider_type: Option<ImProviderType>,
    ) -> Self {
        let trimmed = session_key.trim();
        if let Some(rest) = trimmed.strip_prefix("im:") {
            if let Some((_, after_pid)) = rest.split_once(':') {
                let tail = after_pid
                    .strip_prefix("direct:")
                    .or_else(|| after_pid.strip_prefix("owner:"))
                    .unwrap_or(after_pid);
                if let Some(group_tail) = tail.strip_prefix("group:") {
                    if let Some((chat_id, thread_id)) = group_tail.split_once(":thread:") {
                        return Self::Thread {
                            chat_id: chat_id.to_string(),
                            thread_id: thread_id.to_string(),
                        };
                    }
                    return Self::Group {
                        chat_id: group_tail.to_string(),
                    };
                }
                if let Some(p2p_tail) = tail.strip_prefix("p2p:") {
                    if let Some((chat_id, thread_id)) = p2p_tail.split_once(":thread:") {
                        return Self::Thread {
                            chat_id: chat_id.to_string(),
                            thread_id: thread_id.to_string(),
                        };
                    }
                    return Self::Direct {
                        user_id: non_empty(Some(p2p_tail)).map(ToString::to_string),
                    };
                }
                if let Some(doc_tail) = tail.strip_prefix("doc:") {
                    if let Some((doc_token, comment_id)) = doc_tail.split_once(':') {
                        return Self::DocComment {
                            file_type: None,
                            doc_token: doc_token.to_string(),
                            comment_id: comment_id.to_string(),
                        };
                    }
                    return Self::DocComment {
                        file_type: None,
                        doc_token: doc_tail.to_string(),
                        comment_id: "unknown".to_string(),
                    };
                }
                if let Some(event_tail) = tail.strip_prefix("event:") {
                    if let Some((source, correlation_key)) = event_tail.split_once(':') {
                        return Self::Event {
                            source: source.to_string(),
                            correlation_key: correlation_key.to_string(),
                        };
                    }
                    return Self::Event {
                        source: "webhook".to_string(),
                        correlation_key: event_tail.to_string(),
                    };
                }
            }
        }
        if let Some(rest) = trimmed.strip_prefix("direct:") {
            if let Some((_, uid)) = rest.split_once(':') {
                return Self::Direct {
                    user_id: non_empty(Some(uid)).map(ToString::to_string),
                };
            }
        }
        if let Some(web_id) = trimmed
            .strip_prefix("web:")
            .or_else(|| trimmed.strip_prefix("webui:"))
            .or_else(|| trimmed.strip_prefix("cli:"))
        {
            return Self::from_web_session(web_id);
        }
        if let Some((_, suffix)) = trimmed.split_once(':') {
            if provider_type == Some(ImProviderType::Webhook) {
                return Self::Event {
                    source: "webhook".to_string(),
                    correlation_key: suffix.to_string(),
                };
            }
            if provider_type.is_some() {
                return Self::Direct {
                    user_id: non_empty(Some(suffix)).map(ToString::to_string),
                };
            }
        }
        Self::from_web_session(trimmed)
    }
}

/// Resolve the Manager session key for an inbound event in `per_conversation` mode.
pub fn resolve_per_conversation_session_key(
    provider: &ImProviderConfig,
    event: &ImEvent,
    auto_thread_root_id: Option<&str>,
) -> String {
    let scope = ConversationScope::from_im_event(provider, event, auto_thread_root_id);
    scope.to_manager_session_key(provider, event.source.chat_type.as_deref())
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn first_non_empty<'a>(candidates: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    candidates.into_iter().find_map(non_empty)
}

fn sanitize_scope_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_SCOPE_SEGMENT_CHARS));
    for ch in raw.trim().chars() {
        if out.len() >= MAX_SCOPE_SEGMENT_CHARS {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let cleaned = out.trim_matches('_').to_string();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let mut chars = raw.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im_gateway::types::{
        ImDocCommentContext, ImEventMessage, ImEventSource, ImProviderAgentConfig,
        ImProviderAgentMode, ImProviderManagerSessionScope,
    };

    fn make_provider(provider_type: ImProviderType, id: &str) -> ImProviderConfig {
        ImProviderConfig {
            id: id.to_string(),
            provider_type,
            display_name: id.to_string(),
            enabled: true,
            base_url: None,
            app_id: None,
            secret_ref: None,
            owner_open_id: Some("ou_owner".to_string()),
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: true,
            event_types: Vec::new(),
            agent_config: Some(ImProviderAgentConfig {
                mode: Some(ImProviderAgentMode::Manager),
                manager_session_scope: Some(ImProviderManagerSessionScope::PerConversation),
                ..Default::default()
            }),
            group_thread_auto_follow: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn base_event(provider: &ImProviderConfig, chat_type: &str) -> ImEvent {
        ImEvent {
            event_id: "evt_1".to_string(),
            provider_id: provider.id.clone(),
            provider_type: provider.provider_type,
            event_type: "message.receive".to_string(),
            source: ImEventSource {
                chat_id: Some("oc_chat_1".to_string()),
                chat_type: Some(chat_type.to_string()),
                user_id: Some("ou_owner".to_string()),
                user_name: None,
                sender_type: Some("user".to_string()),
                message_id: Some("om_msg_1".to_string()),
            },
            message: Some(ImEventMessage {
                text: "hello".to_string(),
                ..Default::default()
            }),
            received_at: 1000,
            raw_digest: None,
        }
    }

    #[test]
    fn feishu_normalizes_direct_thread_group_auto_thread_and_doc_comment() {
        let provider = make_provider(ImProviderType::Feishu, "feishu-main");

        // P2P main chat
        let p2p = base_event(&provider, "p2p");
        let scope = ConversationScope::from_im_event(&provider, &p2p, None);
        assert_eq!(
            scope,
            ConversationScope::Direct {
                user_id: Some("ou_owner".to_string())
            }
        );
        assert_eq!(
            scope.to_manager_session_key(&provider, Some("p2p")),
            "feishu-main:ou_owner"
        );

        // P2P topic thread
        let mut p2p_thread = base_event(&provider, "p2p");
        p2p_thread.message.as_mut().unwrap().thread_id = Some("omt_p2p_topic".to_string());
        let scope = ConversationScope::from_im_event(&provider, &p2p_thread, None);
        assert_eq!(
            scope,
            ConversationScope::Thread {
                chat_id: "oc_chat_1".to_string(),
                thread_id: "omt_p2p_topic".to_string(),
            }
        );
        assert_eq!(
            scope.to_manager_session_key(&provider, Some("p2p")),
            "im:feishu-main:p2p:oc_chat_1:thread:omt_p2p_topic"
        );

        // Group main chat (pure group)
        let group = base_event(&provider, "group");
        let scope = ConversationScope::from_im_event(&provider, &group, None);
        assert_eq!(
            scope,
            ConversationScope::Group {
                chat_id: "oc_chat_1".to_string(),
            }
        );
        assert_eq!(
            scope.to_manager_session_key(&provider, Some("group")),
            "im:feishu-main:group:oc_chat_1"
        );

        // Group main chat with auto-thread root
        let scope = ConversationScope::from_im_event(&provider, &group, Some("om_msg_1"));
        assert_eq!(
            scope,
            ConversationScope::Thread {
                chat_id: "oc_chat_1".to_string(),
                thread_id: "root:om_msg_1".to_string(),
            }
        );
        assert_eq!(
            scope.to_manager_session_key(&provider, Some("group")),
            "im:feishu-main:group:oc_chat_1:thread:root:om_msg_1"
        );

        // Group thread
        let mut group_thread = base_event(&provider, "group");
        group_thread.message.as_mut().unwrap().thread_id = Some("omt_grp_1".to_string());
        let scope = ConversationScope::from_im_event(&provider, &group_thread, None);
        assert_eq!(
            scope.to_manager_session_key(&provider, Some("group")),
            "im:feishu-main:group:oc_chat_1:thread:omt_grp_1"
        );

        // Doc comment
        let mut doc_event = base_event(&provider, "p2p");
        doc_event.message.as_mut().unwrap().doc_comment = Some(ImDocCommentContext {
            file_type: "docx".to_string(),
            file_token: "doxcnABC".to_string(),
            comment_id: "cmt_42".to_string(),
            ..Default::default()
        });
        let scope = ConversationScope::from_im_event(&provider, &doc_event, None);
        assert_eq!(
            scope,
            ConversationScope::DocComment {
                file_type: Some("docx".to_string()),
                doc_token: "doxcnABC".to_string(),
                comment_id: "cmt_42".to_string(),
            }
        );
        assert_eq!(
            scope.to_manager_session_key(&provider, Some("p2p")),
            "im:feishu-main:doc:doxcnABC:cmt_42"
        );
        assert_eq!(scope.compact_label(), "doc:doxcnABC#cmt_42");
    }

    #[test]
    fn weixin_isolates_distinct_dm_users_and_groups() {
        let provider = make_provider(ImProviderType::Weixin, "wx-main");

        let mut dm_a = base_event(&provider, "p2p");
        dm_a.source.user_id = Some("wx_user_a".to_string());
        dm_a.source.chat_id = Some("wx_user_a".to_string());
        let mut dm_b = base_event(&provider, "p2p");
        dm_b.source.user_id = Some("wx_user_b".to_string());
        dm_b.source.chat_id = Some("wx_user_b".to_string());

        let key_a = resolve_per_conversation_session_key(&provider, &dm_a, None);
        let key_b = resolve_per_conversation_session_key(&provider, &dm_b, None);
        assert_eq!(key_a, "wx-main:wx_user_a");
        assert_eq!(key_b, "wx-main:wx_user_b");
        assert_ne!(key_a, key_b);

        let mut wx_group = base_event(&provider, "group");
        wx_group.source.chat_id = Some("wx_room_9".to_string());
        wx_group.source.user_id = Some("wx_user_a".to_string());
        let group_key = resolve_per_conversation_session_key(&provider, &wx_group, None);
        assert_eq!(group_key, "im:wx-main:group:wx_room_9");
    }

    #[test]
    fn webhook_normalizes_by_event_source_and_correlation_key() {
        let provider = make_provider(ImProviderType::Webhook, "hook-ci");
        let mut evt = base_event(&provider, "event");
        evt.event_type = "github.pr".to_string();
        evt.source.chat_id = Some("repo/pr#732".to_string());

        let scope = ConversationScope::from_im_event(&provider, &evt, None);
        assert_eq!(
            scope,
            ConversationScope::Event {
                source: "github.pr".to_string(),
                correlation_key: "repo_pr_732".to_string(),
            }
        );
        assert_eq!(
            scope.to_manager_session_key(&provider, Some("event")),
            "im:hook-ci:event:github.pr:repo_pr_732"
        );
        assert_eq!(scope.compact_label(), "event:github.pr:repo_pr_732");
    }

    #[test]
    fn infer_from_session_key_roundtrips_all_scopes() {
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:feishu-main:p2p:oc_1:thread:omt_2",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::Thread {
                chat_id: "oc_1".into(),
                thread_id: "omt_2".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:feishu-main:group:oc_1:thread:omt_3",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::Thread {
                chat_id: "oc_1".into(),
                thread_id: "omt_3".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:feishu-main:group:oc_1",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::Group {
                chat_id: "oc_1".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:feishu-main:doc:dox_1:cmt_9",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::DocComment {
                file_type: None,
                doc_token: "dox_1".into(),
                comment_id: "cmt_9".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:hook:event:github:pr_1",
                Some(ImProviderType::Webhook)
            ),
            ConversationScope::Event {
                source: "github".into(),
                correlation_key: "pr_1".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key("web:sess-42", None),
            ConversationScope::Web {
                session_id: "sess-42".into()
            }
        );
    }

    #[test]
    fn covers_scope_edge_branches_truncation_and_all_key_fallbacks() {
        let mut feishu = make_provider(ImProviderType::Feishu, "feishu-edge");
        feishu.owner_open_id = None;
        let scope_none = ConversationScope::Direct { user_id: None };
        assert_eq!(scope_none.kind_label(), "direct");
        assert_eq!(scope_none.compact_label(), "direct");
        assert_eq!(
            scope_none.to_manager_session_key(&feishu, Some("p2p")),
            "feishu-edge"
        );
        let scope_web = ConversationScope::from_web_session("web:already-prefixed");
        assert_eq!(scope_web.kind_label(), "web");
        assert_eq!(
            scope_web.to_manager_session_key(&feishu, None),
            "web:web_already-prefixed"
        );
        let pre = ConversationScope::Web {
            session_id: "web:s1".to_string(),
        };
        assert_eq!(pre.to_manager_session_key(&feishu, None), "web:s1");

        let webhook = make_provider(ImProviderType::Webhook, "hook-1");
        assert_eq!(
            ConversationScope::Direct {
                user_id: Some("u1".into())
            }
            .to_manager_session_key(&webhook, None),
            "hook-1:u1"
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "direct:feishu-1:ou_2",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::Direct {
                user_id: Some("ou_2".into())
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:feishu-1:p2p:ou_3",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::Direct {
                user_id: Some("ou_3".into())
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:feishu-1:doc:onlytoken",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::DocComment {
                file_type: None,
                doc_token: "onlytoken".into(),
                comment_id: "unknown".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "im:hook-1:event:onlycorr",
                Some(ImProviderType::Webhook)
            ),
            ConversationScope::Event {
                source: "webhook".into(),
                correlation_key: "onlycorr".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "hook-1:corr_9",
                Some(ImProviderType::Webhook)
            ),
            ConversationScope::Event {
                source: "webhook".into(),
                correlation_key: "corr_9".into()
            }
        );
        assert_eq!(
            ConversationScope::infer_from_session_key(
                "feishu-1:ou_9",
                Some(ImProviderType::Feishu)
            ),
            ConversationScope::Direct {
                user_id: Some("ou_9".into())
            }
        );
        // Sanitization of empty/symbol-only & long segments + compact label truncation
        assert_eq!(sanitize_scope_segment("///"), "default");
        let long_seg = "a".repeat(120);
        assert_eq!(
            sanitize_scope_segment(&long_seg).len(),
            MAX_SCOPE_SEGMENT_CHARS
        );
        let long_scope = ConversationScope::Group {
            chat_id: "x".repeat(90),
        };
        assert!(long_scope.compact_label().ends_with('…'));
    }
}
