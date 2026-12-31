use super::*;
use crate::im_gateway::types::{
    ImEventMessage, ImEventSource, ImProviderAgentConfig, ImProviderAgentMode,
    ImProviderManagerSessionScope,
};

fn make_provider(id: &str, provider_type: ImProviderType, owner: Option<&str>) -> ImProviderConfig {
    ImProviderConfig {
        id: id.to_string(),
        provider_type,
        display_name: id.to_string(),
        enabled: true,
        base_url: None,
        app_id: None,
        secret_ref: None,
        owner_open_id: owner.map(ToString::to_string),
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

#[test]
fn aggregates_cross_provider_sessions_by_normalized_workspace_and_caps_summary_to_5() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("shared-ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ws_with_dots = ws.join(".").join("sub").join("..");
    let normalized_ws = normalize_workspace_dir(&ws);
    assert_eq!(normalize_workspace_dir(&ws_with_dots), normalized_ws);

    let mut states = Vec::new();
    for (idx, (key, pid, ptype, scope, status, ts, msg)) in [
        (
            "feishu-main:ou_owner",
            "feishu-main",
            "feishu",
            "direct:ou_owner",
            "idle",
            1000,
            "Self session",
        ),
        (
            "im:feishu-main:group:oc_1:thread:omt_1",
            "feishu-main",
            "feishu",
            "thread:omt_1",
            "running",
            2000,
            "Investigating CI failure",
        ),
        (
            "wx-main:wx_owner",
            "wx-main",
            "weixin",
            "direct:wx_owner",
            "idle",
            3000,
            "Checking deploy context_token=secret_wx_tok_123",
        ),
        (
            "im:hook-ci:event:github:pr_9",
            "hook-ci",
            "webhook",
            "event:github:pr_9",
            "running",
            1500,
            "PR #9 opened",
        ),
        (
            "web:sess-1",
            "",
            "web",
            "web:sess-1",
            "idle",
            2500,
            "Reviewing architecture",
        ),
        (
            "im:feishu-main:doc:dox_1:cmt_1",
            "feishu-main",
            "feishu",
            "doc:dox_1#cmt_1",
            "idle",
            2200,
            "Doc review comment",
        ),
        (
            "im:feishu-main:group:oc_2",
            "feishu-main",
            "feishu",
            "group:oc_2",
            "idle",
            1200,
            "Older group chat",
        ),
        (
            "mgr-worker:feishu-main:wt_1",
            "feishu-main",
            "feishu",
            "worker",
            "running",
            9999,
            "Must be excluded",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        states.push(ImAgentSessionState {
            session_key: key.to_string(),
            adapter: "codex".to_string(),
            work_dir: Some(if idx % 2 == 0 {
                ws.display().to_string()
            } else {
                ws_with_dots.display().to_string()
            }),
            provider_id: (!pid.is_empty()).then(|| pid.to_string()),
            provider_type: Some(ptype.to_string()),
            conversation_scope: Some(scope.to_string()),
            status: Some(status.to_string()),
            last_user_message: Some(msg.to_string()),
            updated_at: ts,
            updated_seq: idx as u64 + 1,
            ..Default::default()
        });
    }

    // Different workspace session must never appear
    let other_ws = dir.path().join("other-ws");
    std::fs::create_dir_all(&other_ws).unwrap();
    states.push(ImAgentSessionState {
        session_key: "feishu-other:ou_other".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(other_ws.display().to_string()),
        last_user_message: Some("Isolated workspace".to_string()),
        updated_at: 9999,
        ..Default::default()
    });

    let active = HashSet::new();
    let peers = list_workspace_peers_from_states(
        &normalized_ws,
        Some("feishu-main:ou_owner"),
        &states,
        None,
        &active,
        &[],
        MAX_PEER_SUMMARY_ENTRIES,
        3500,
    );

    // Excluded: self, worker, other workspace -> capped to 5, running first!
    assert_eq!(peers.len(), 5);
    assert_eq!(
        peers[0].session_key,
        "im:feishu-main:group:oc_1:thread:omt_1"
    );
    assert_eq!(peers[0].status, "running");
    assert_eq!(peers[1].session_key, "im:hook-ci:event:github:pr_9");
    assert_eq!(peers[1].status, "running");
    assert_eq!(peers[2].session_key, "wx-main:wx_owner");
    assert!(peers[2]
        .last_activity
        .as_deref()
        .unwrap()
        .contains("[REDACTED]"));
    assert!(!peers[2]
        .last_activity
        .as_deref()
        .unwrap()
        .contains("secret_wx_tok_123"));

    let summary = render_peer_sessions_summary_block(&peers).unwrap();
    let lines: Vec<&str> = summary.lines().collect();
    assert_eq!(lines.len(), 6); // header + 5 single-line peer entries
    assert!(!summary.contains("feishu-main:ou_owner"));
    assert!(!summary.contains("mgr-worker:"));
    assert!(!summary.contains("feishu-other:ou_other"));
}

#[test]
fn enforces_strict_owner_peer_visibility_boundaries() {
    let feishu = make_provider("feishu-main", ImProviderType::Feishu, Some("ou_owner"));
    let webhook = make_provider("hook-ci", ImProviderType::Webhook, None);
    let weixin = make_provider("wx-main", ImProviderType::Weixin, Some("wx_owner"));

    assert!(can_session_view_peers(
        &feishu,
        "feishu-main:ou_owner",
        false
    ));
    assert!(can_session_view_peers(
        &feishu,
        "im:feishu-main:owner:group:oc_1:thread:omt_1",
        true
    ));
    assert!(!can_session_view_peers(
        &feishu,
        "im:feishu-main:group:oc_1:thread:omt_1",
        true
    ));
    assert!(!can_session_view_peers(
        &feishu,
        "feishu-main:ou_guest",
        false
    ));
    assert!(!can_session_view_peers(
        &webhook,
        "im:hook-ci:event:github:pr_1",
        false
    ));
    assert!(can_session_view_peers(&weixin, "wx-main:wx_owner", false));
    assert!(!can_session_view_peers(&weixin, "wx-main:wx_other", false));
    assert!(!can_session_view_peers(
        &weixin,
        "im:wx-main:group:room_1",
        true
    ));

    let non_owner_group_evt = ImEvent {
        event_id: "e1".into(),
        provider_id: "feishu-main".into(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".into(),
        source: ImEventSource {
            chat_id: Some("oc_grp".into()),
            chat_type: Some("group".into()),
            user_id: Some("ou_guest".into()),
            ..Default::default()
        },
        message: Some(ImEventMessage {
            text: "hi".into(),
            ..Default::default()
        }),
        received_at: 1,
        raw_digest: None,
    };
    assert_eq!(
        evaluate_event_peer_trust(&feishu, &non_owner_group_evt, None),
        PeerTrustLevel::Untrusted
    );

    let webhook_evt = ImEvent {
        provider_id: "hook-ci".into(),
        provider_type: ImProviderType::Webhook,
        ..non_owner_group_evt.clone()
    };
    assert_eq!(
        evaluate_event_peer_trust(&webhook, &webhook_evt, None),
        PeerTrustLevel::Untrusted
    );
}

#[test]
fn redacts_secrets_and_context_tokens_and_bounds_read_turns() {
    let state = ImAgentSessionState {
        session_key: "wx-main:wx_owner".to_string(),
        adapter: "codex".to_string(),
        messages: vec![
            ImAgentSessionMessage {
                role: "user".to_string(),
                content: r#"Check token context_token="wx_secret_abc" and Authorization: Bearer sk-testsecret1234567890"#.to_string(),
                timestamp: Some(100),
                content_parts: None,
            },
            ImAgentSessionMessage {
                role: "assistant".to_string(),
                content: "a".repeat(300),
                timestamp: Some(200),
                content_parts: None,
            },
        ],
        updated_at: 200,
        ..Default::default()
    };

    let (total, turns) = read_peer_session_turns("wx-main:wx_owner", Some(&state), None, 10, 100);
    assert_eq!(total, 2);
    assert_eq!(turns.len(), 2);
    assert!(!turns[0].content.contains("wx_secret_abc"));
    assert!(!turns[0].content.contains("sk-testsecret1234567890"));
    assert!(turns[0].content.contains("[REDACTED]"));
    assert!(turns[1].truncated);
    assert_eq!(turns[1].content.chars().count(), 101); // 100 + '…'
}

#[test]
fn covers_live_hints_trust_matrix_jsonl_history_and_ancestor_normalization() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws-a");
    std::fs::create_dir_all(&ws).unwrap();
    let future_sub = ws.join("not_created_yet").join("nested");
    let norm_future = normalize_workspace_dir(&future_sub);
    assert!(norm_future.ends_with("/ws-a/not_created_yet/nested"));
    assert_eq!(normalize_workspace_dir(Path::new("   ")), "");

    // Trust checks for Weixin group, non-owner Weixin DM, and Feishu persisted states
    let p_store = ImProviderStore::new(dir.path());
    let g_store = ImGroupContextStore::new(dir.path());
    let feishu = make_provider("feishu-t", ImProviderType::Feishu, Some("ou_owner"));
    let weixin = make_provider("wx-t", ImProviderType::Weixin, Some("wx_owner"));
    let webhook = make_provider("hook-t", ImProviderType::Webhook, None);
    p_store.add(feishu.clone()).unwrap();
    p_store.add(weixin.clone()).unwrap();
    p_store.add(webhook.clone()).unwrap();

    let wx_grp_evt = ImEvent {
        event_id: "w1".into(),
        provider_id: "wx-t".into(),
        provider_type: ImProviderType::Weixin,
        event_type: "message.receive".into(),
        source: ImEventSource {
            chat_id: Some("room1".into()),
            chat_type: Some("group".into()),
            user_id: Some("wx_owner".into()),
            ..Default::default()
        },
        message: Some(ImEventMessage::default()),
        received_at: 1,
        raw_digest: None,
    };
    assert_eq!(
        evaluate_event_peer_trust(&weixin, &wx_grp_evt, Some(&g_store)),
        PeerTrustLevel::Untrusted
    );
    let mut wx_other_dm = wx_grp_evt.clone();
    wx_other_dm.source.chat_type = Some("p2p".into());
    wx_other_dm.source.user_id = Some("wx_stranger".into());
    assert_eq!(
        evaluate_event_peer_trust(&weixin, &wx_other_dm, Some(&g_store)),
        PeerTrustLevel::Untrusted
    );

    let untrusted_state = ImAgentSessionState {
        session_key: "feishu-t:ou_owner".into(),
        adapter: "codex".into(),
        trust_level: Some("untrusted".into()),
        ..Default::default()
    };
    assert!(!is_session_trusted_owner_for_peer_access(
        "feishu-t:ou_owner",
        Some(&untrusted_state),
        &p_store,
        &g_store
    ));
    assert!(!is_session_trusted_owner_for_peer_access(
        "mgr-worker:feishu-t:wt_1",
        None,
        &p_store,
        &g_store
    ));
    assert!(!is_session_trusted_owner_for_peer_access(
        "im:feishu-t:group:oc_1",
        None,
        &p_store,
        &g_store
    ));
    assert!(!is_session_trusted_owner_for_peer_access(
        "feishu-t:ou_other",
        None,
        &p_store,
        &g_store
    ));
    assert!(!is_session_trusted_owner_for_peer_access(
        "im:wx-t:group:room_1",
        None,
        &p_store,
        &g_store
    ));
    assert!(!is_session_trusted_owner_for_peer_access(
        "wx-t:wx_stranger",
        None,
        &p_store,
        &g_store
    ));
    assert!(is_session_trusted_owner_for_peer_access(
        "wx-t:wx_owner",
        None,
        &p_store,
        &g_store
    ));
    assert!(is_session_trusted_owner_for_peer_access(
        "web:local-ui",
        None,
        &p_store,
        &g_store
    ));

    // Live hints merge into existing state AND create standalone live entries
    let norm_ws = normalize_workspace_dir(&ws);
    let existing_state = ImAgentSessionState {
        session_key: "feishu-t:ou_owner".into(),
        adapter: "codex".into(),
        work_dir: Some(ws.display().to_string()),
        updated_at: 100,
        ..Default::default()
    };
    let hints = vec![
        LiveSessionPeerHint {
            session_key: "feishu-t:ou_owner".into(),
            work_dir: Some(ws.display().to_string()),
            title: Some("Updated live title".into()),
            last_user_message: Some("Live user prompt".into()),
            last_response: None,
            updated_at: 500,
            is_running: true,
        },
        LiveSessionPeerHint {
            session_key: "web:live-only".into(),
            work_dir: Some(ws.display().to_string()),
            title: Some("Web session".into()),
            last_user_message: Some("Exploring code".into()),
            last_response: None,
            updated_at: 400,
            is_running: false,
        },
        LiveSessionPeerHint {
            session_key: "hook-t:evt-live".into(),
            work_dir: Some(ws.display().to_string()),
            title: None,
            last_user_message: None,
            last_response: Some("Hook handled".into()),
            updated_at: 300,
            is_running: false,
        },
    ];
    let peers = list_workspace_peers_from_states(
        &norm_ws,
        None,
        &[existing_state],
        Some(&p_store),
        &HashSet::new(),
        &hints,
        10,
        600,
    );
    assert_eq!(peers.len(), 3);
    assert_eq!(peers[0].session_key, "feishu-t:ou_owner");
    assert_eq!(peers[0].status, "running");
    assert_eq!(peers[0].last_activity.as_deref(), Some("Live user prompt"));
    assert!(peers.iter().any(|p| p.session_key == "web:live-only"));
    assert!(peers
        .iter()
        .any(|p| p.session_key == "hook-t:evt-live" && p.trust_level == "untrusted"));

    // Empty peer summary returns None
    assert!(render_peer_sessions_summary_block(&[]).is_none());

    // read_peer_session_turns covers live_history and fallback last_user_message/last_response
    let live_hist = vec![
        bifrost_agent::ChatMessage::user("Live question"),
        bifrost_agent::ChatMessage::assistant("Live answer"),
    ];
    let (tot, turns) = read_peer_session_turns("web:live-only", None, Some(&live_hist), 5, 200);
    assert_eq!(tot, 2);
    assert_eq!(turns[0].content, "Live question");

    let fallback_state = ImAgentSessionState {
        session_key: "web:fb".into(),
        adapter: "codex".into(),
        last_user_message: Some("Fallback user".into()),
        last_response: Some("Fallback assistant".into()),
        updated_at: 99,
        ..Default::default()
    };
    let (tot_fb, turns_fb) = read_peer_session_turns("web:fb", Some(&fallback_state), None, 5, 200);
    assert_eq!(tot_fb, 2);
    assert_eq!(turns_fb[1].content, "Fallback assistant");

    // push_bounded_message caps ring buffer at MAX_PERSISTED_PEER_MESSAGES
    let mut ring = Vec::new();
    for idx in 0..(MAX_PERSISTED_PEER_MESSAGES + 5) {
        push_bounded_message(&mut ring, "user", format!("msg-{idx}"), idx as u64);
    }
    assert_eq!(ring.len(), MAX_PERSISTED_PEER_MESSAGES);
    assert_eq!(ring[0].content, "msg-5");

    // provider_type_label + infer_provider_id_from_key coverage
    assert_eq!(provider_type_label(ImProviderType::WeChat), "we_chat");
    assert_eq!(
        infer_provider_id_from_key("direct:feishu-1:ou_1").as_deref(),
        Some("feishu-1")
    );
    assert_eq!(infer_provider_id_from_key("web:s1"), None);
}
