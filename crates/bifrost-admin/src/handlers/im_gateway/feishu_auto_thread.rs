use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EventThreadReplyTarget<'a> {
    pub(super) reply_to_message_id: &'a str,
    pub(super) existing_thread_id: Option<&'a str>,
    pub(super) auto_thread_root_message_id: Option<&'a str>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct AgentReplyReceipt {
    pub(super) message_id: Option<String>,
    pub(super) thread_id: Option<String>,
}

/// Returns `true` when `event` is a Feishu group main-chat message (not already inside a thread)
/// and the provider has group auto-thread mode enabled (`effective_group_reply_in_thread() == true`).
pub(super) fn is_feishu_group_auto_thread_event(
    provider: &ImProviderConfig,
    event: &ImEvent,
) -> bool {
    if provider.provider_type != ImProviderType::Feishu
        || !provider.effective_group_reply_in_thread()
        || !crate::im_gateway::group_context::is_feishu_group_event(event)
        || is_feishu_doc_comment_event(event)
    {
        return false;
    }
    let already_in_thread = event
        .message
        .as_ref()
        .and_then(|message| message.thread_id.as_deref())
        .map(str::trim)
        .is_some_and(|tid| !tid.is_empty());
    if already_in_thread {
        return false;
    }
    event
        .source
        .message_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|id| !id.is_empty())
}

/// Resolve thread-aware reply routing for any inbound event:
/// - Already inside a Feishu thread (`thread_id.is_some()`): always reply in thread, regardless of switch.
/// - Feishu group main-chat event with `effective_group_reply_in_thread() == true`: reply to `om_root`
///   with `reply_in_thread = true` so Feishu creates a new thread around `om_root`.
/// - Pure group mode (`group_reply_in_thread == false`), P2P direct chats, doc comments, and non-Feishu
///   providers: returns `None` (no forced thread reply).
pub(super) fn resolve_event_thread_reply_target<'a>(
    provider: &ImProviderConfig,
    event: &'a ImEvent,
) -> Option<EventThreadReplyTarget<'a>> {
    if let Some((thread_id, reply_msg_id)) = event_thread_reply_context(event) {
        return Some(EventThreadReplyTarget {
            reply_to_message_id: reply_msg_id,
            existing_thread_id: Some(thread_id),
            auto_thread_root_message_id: None,
        });
    }
    if is_feishu_group_auto_thread_event(provider, event) {
        let reply_msg_id = event
            .source
            .message_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())?;
        return Some(EventThreadReplyTarget {
            reply_to_message_id: reply_msg_id,
            existing_thread_id: None,
            auto_thread_root_message_id: Some(reply_msg_id),
        });
    }
    None
}

/// Apply `:direct:` mode prefix to a canonical group/thread session key when the provider is in Direct mode.
pub(super) fn apply_provider_mode_session_key_prefix(
    provider: &ImProviderConfig,
    base_key: String,
) -> String {
    if provider.is_manager_mode() {
        return base_key;
    }
    if let Some(rest) = base_key.strip_prefix("im:") {
        if let Some((pid, suffix)) = rest.split_once(':') {
            if !suffix.starts_with("direct:") {
                return format!("im:{pid}:direct:{suffix}");
            }
        }
    }
    base_key
}

/// Idempotently persist a `FeishuThreadBinding` once the first `reply_in_thread = true` reply
/// creates a Feishu thread (`omt_...`) from a group main-chat root message (`om_root`).
///
/// Subsequent follow-up messages inside `omt_...` will match this binding and resume the exact
/// same Bifrost session (`derived_session_key`), runner, work_dir, and external conversation.
#[allow(clippy::too_many_arguments)]
pub(super) fn persist_auto_thread_binding(
    store: &ImGroupContextStore,
    provider_id: &str,
    chat_id: &str,
    feishu_thread_id: &str,
    root_message_id: &str,
    session_key: Option<&str>,
    runner_id: Option<&str>,
    adapter: Option<&str>,
    external_thread_id: Option<&str>,
    now: u64,
) -> Option<crate::im_gateway::group_context::FeishuThreadBinding> {
    let provider_id = provider_id.trim();
    let chat_id = chat_id.trim();
    let feishu_thread_id = feishu_thread_id.trim();
    let root_message_id = root_message_id.trim();
    if provider_id.is_empty()
        || chat_id.is_empty()
        || feishu_thread_id.is_empty()
        || root_message_id.is_empty()
    {
        return None;
    }
    let derived_session_key = session_key
        .map(crate::im_gateway::group_context::canonical_group_session_key)
        .filter(|key| key.contains(":thread:"))
        .unwrap_or_else(|| {
            crate::im_gateway::group_context::build_group_auto_thread_session_key(
                provider_id,
                chat_id,
                root_message_id,
            )
        });
    let binding = crate::im_gateway::group_context::FeishuThreadBinding {
        provider_id: provider_id.to_string(),
        chat_id: chat_id.to_string(),
        feishu_thread_id: feishu_thread_id.to_string(),
        root_message_id: root_message_id.to_string(),
        derived_session_key: derived_session_key.clone(),
        source_kind: "auto_thread".to_string(),
        source_message_id: root_message_id.to_string(),
        source_adapter: adapter
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string),
        source_thread_id: external_thread_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToString::to_string),
        source_turn_id: None,
        trigger_message_id: root_message_id.to_string(),
        initial_message: String::new(),
        fallback_message: None,
        initial_event_json: None,
        state: "ready".to_string(),
        auto_follow: None,
        last_bot_active_at: Some(now),
        last_observed_seq: 0,
    };
    match store.claim_feishu_thread_binding(&binding, now) {
        Ok(claimed) => {
            if let Err(error) = store.initialize_feishu_thread_session_settings(
                provider_id,
                chat_id,
                &claimed.derived_session_key,
                runner_id,
                now,
            ) {
                warn!(
                    provider_id,
                    chat_id,
                    feishu_thread_id,
                    error = %error,
                    "failed to initialize Feishu auto-thread session settings"
                );
            }
            Some(claimed)
        }
        Err(error) => {
            warn!(
                provider_id,
                chat_id,
                feishu_thread_id,
                root_message_id,
                error = %error,
                "failed to persist Feishu auto-thread binding"
            );
            None
        }
    }
}

/// Capture and persist an auto-thread binding when an outbound reply to a Feishu group main-chat
/// event returns a newly created Feishu `thread_id` (`omt_...`).
#[allow(clippy::too_many_arguments)]
pub(super) fn capture_auto_thread_binding_from_event(
    store: &ImGroupContextStore,
    provider: &ImProviderConfig,
    event: &ImEvent,
    returned_thread_id: Option<&str>,
    session_key: Option<&str>,
    runner_id: Option<&str>,
    adapter: Option<&str>,
    external_thread_id: Option<&str>,
) {
    if !is_feishu_group_auto_thread_event(provider, event) {
        return;
    }
    let Some(feishu_thread_id) = returned_thread_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let Some(chat_id) = event
        .source
        .chat_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let Some(root_message_id) = event
        .source
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let _ = persist_auto_thread_binding(
        store,
        &provider.id,
        chat_id,
        feishu_thread_id,
        root_message_id,
        session_key,
        runner_id,
        adapter,
        external_thread_id,
        now_ms(),
    );
}

pub(super) async fn send_agent_reply_and_capture_auto_thread(
    client: &ImProviderClient,
    provider: &ImProviderConfig,
    event: &ImEvent,
    reply_text: &str,
    message_log_store: &Arc<ImMessageLogStore>,
    group_context_store: &Arc<ImGroupContextStore>,
    session_key: Option<&str>,
) {
    let receipt = send_agent_reply_from_work_dir_with_receipt(
        client,
        provider,
        event,
        reply_text,
        message_log_store,
        None,
    )
    .await;
    capture_auto_thread_binding_from_event(
        group_context_store,
        provider,
        event,
        receipt.thread_id.as_deref(),
        session_key,
        None,
        None,
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feishu_provider(group_reply_in_thread: Option<bool>) -> ImProviderConfig {
        ImProviderConfig {
            id: "feishu-main".to_string(),
            provider_type: ImProviderType::Feishu,
            display_name: "Feishu".to_string(),
            enabled: true,
            base_url: None,
            app_id: Some("cli_bot".to_string()),
            secret_ref: None,
            owner_open_id: Some("ou_owner".to_string()),
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: true,
            event_types: Vec::new(),
            agent_config: group_reply_in_thread.map(|flag| ImProviderAgentConfig {
                group_reply_in_thread: Some(flag),
                ..Default::default()
            }),
            group_thread_auto_follow: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn group_event(thread_id: Option<&str>, message_id: Option<&str>) -> ImEvent {
        ImEvent {
            event_id: "evt_1".to_string(),
            provider_id: "feishu-main".to_string(),
            provider_type: ImProviderType::Feishu,
            event_type: "message.receive".to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("oc_group".to_string()),
                chat_type: Some("group".to_string()),
                user_id: Some("ou_user".to_string()),
                message_id: message_id.map(ToString::to_string),
                ..Default::default()
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: "@_user_1 hello".to_string(),
                thread_id: thread_id.map(ToString::to_string),
                root_id: thread_id.map(|_| "om_root".to_string()),
                ..Default::default()
            }),
            received_at: 100,
            raw_digest: None,
        }
    }

    #[test]
    fn default_switch_enables_auto_thread_for_group_main_chat_only() {
        let default_provider = feishu_provider(None);
        assert!(default_provider.effective_group_reply_in_thread());

        let main_chat = group_event(None, Some("om_root"));
        let target = resolve_event_thread_reply_target(&default_provider, &main_chat)
            .expect("auto thread target");
        assert_eq!(target.reply_to_message_id, "om_root");
        assert_eq!(target.existing_thread_id, None);
        assert_eq!(target.auto_thread_root_message_id, Some("om_root"));

        // Disabled switch falls back to pure group mode
        let pure_group_provider = feishu_provider(Some(false));
        assert!(!pure_group_provider.effective_group_reply_in_thread());
        assert_eq!(
            resolve_event_thread_reply_target(&pure_group_provider, &main_chat),
            None
        );

        // Existing thread ALWAYS replies in thread even when switch is false
        let existing_thread = group_event(Some("omt_existing"), Some("om_leaf"));
        let target = resolve_event_thread_reply_target(&pure_group_provider, &existing_thread)
            .expect("existing thread target");
        assert_eq!(target.reply_to_message_id, "om_leaf");
        assert_eq!(target.existing_thread_id, Some("omt_existing"));
        assert_eq!(target.auto_thread_root_message_id, None);

        // P2P direct chat is unaffected
        let mut p2p = group_event(None, Some("om_p2p"));
        p2p.source.chat_type = Some("p2p".to_string());
        assert_eq!(
            resolve_event_thread_reply_target(&default_provider, &p2p),
            None
        );

        // Non-Feishu provider is unaffected
        let mut weixin = feishu_provider(Some(true));
        weixin.provider_type = ImProviderType::Weixin;
        let mut weixin_ev = group_event(None, Some("om_wx"));
        weixin_ev.provider_type = ImProviderType::Weixin;
        assert_eq!(resolve_event_thread_reply_target(&weixin, &weixin_ev), None);
    }

    #[test]
    fn persist_auto_thread_binding_is_idempotent_and_inherits_group_settings() {
        let temp = tempfile::tempdir().unwrap();
        let store = ImGroupContextStore::new(temp.path());
        let provider = feishu_provider(None);
        let ev = group_event(None, Some("om_root"));
        store.record_event(&ev, "event").unwrap();
        let group_key =
            crate::im_gateway::group_context::build_group_session_key(&provider.id, "oc_group");
        store
            .set_work_dir_by_session(&group_key, "/tmp/team-repo") // windows-pitfall-ok: opaque stored string fixture
            .unwrap();
        store
            .set_runner_id_by_session(&group_key, "codex-team")
            .unwrap();

        capture_auto_thread_binding_from_event(
            &store,
            &provider,
            &ev,
            Some("omt_auto_1"),
            Some("im:feishu-main:direct:group:oc_group:thread:root:om_root"),
            None,
            Some("codex"),
            Some("ext_thr_1"),
        );

        let binding = store
            .feishu_thread_binding(&provider.id, "oc_group", "omt_auto_1")
            .unwrap()
            .expect("binding persisted");
        assert_eq!(binding.root_message_id, "om_root");
        assert_eq!(
            binding.derived_session_key,
            "im:feishu-main:group:oc_group:thread:root:om_root"
        );
        assert_eq!(binding.source_kind, "auto_thread");
        assert_eq!(binding.state, "ready");
        assert_eq!(binding.source_thread_id.as_deref(), Some("ext_thr_1"));

        let by_root = store
            .feishu_thread_binding_by_root_message(&provider.id, "oc_group", "om_root")
            .unwrap()
            .expect("lookup by root");
        assert_eq!(by_root.feishu_thread_id, "omt_auto_1");

        // Inherits group work_dir & runner_id in both Manager and Direct session key forms
        assert_eq!(
            store
                .work_dir_by_session("im:feishu-main:direct:group:oc_group:thread:root:om_root")
                .unwrap(),
            Some(PathBuf::from("/tmp/team-repo")) // windows-pitfall-ok: opaque stored string fixture
        );
        assert_eq!(
            store
                .runner_id_by_session("im:feishu-main:group:oc_group:thread:root:om_root")
                .unwrap()
                .as_deref(),
            Some("codex-team")
        );

        // Guard branches: empty fields and non-`im:` direct-mode keys
        assert!(persist_auto_thread_binding(
            &store, "", "oc_group", "omt_x", "om_x", None, None, None, None, 1
        )
        .is_none());
        capture_auto_thread_binding_from_event(
            &store, &provider, &ev, None, None, None, None, None,
        );
        let mut direct_provider = feishu_provider(None);
        direct_provider.agent_config = Some(ImProviderAgentConfig {
            mode: Some(crate::im_gateway::types::ImProviderAgentMode::Direct),
            ..Default::default()
        });
        assert_eq!(
            apply_provider_mode_session_key_prefix(&direct_provider, "plain:session".to_string()),
            "plain:session"
        );
    }
}
