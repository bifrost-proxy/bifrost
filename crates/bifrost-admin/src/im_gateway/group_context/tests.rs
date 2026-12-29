use super::*;
use crate::im_gateway::types::{ImEventSource, ImImageAttachment, ImImageSource, ImProviderType};

fn group_event(
    event_id: &str,
    chat_id: &str,
    sender: &str,
    text: &str,
    mentions: Vec<ImMention>,
    received_at: u64,
) -> ImEvent {
    ImEvent {
        event_id: event_id.to_string(),
        provider_id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: ImEventSource {
            chat_id: Some(chat_id.to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some(sender.to_string()),
            user_name: None,
            sender_type: Some("user".to_string()),
            message_id: Some(event_id.to_string()),
        },
        message: Some(ImEventMessage {
            text: text.to_string(),
            mentions,
            images: Vec::new(),
            files: Vec::new(),
            reply_to: None,
            raw_type: Some("text".to_string()),
            raw_content: Some(serde_json::json!({"text": text})),
            create_time: Some(received_at),
            update_time: None,
            root_id: None,
            parent_id: None,
            thread_id: None,
            doc_comment: None,
        }),
        received_at,
        raw_digest: None,
    }
}

fn bot_mention() -> ImMention {
    ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_bot".to_string()),
        name: Some("Bifrost".to_string()),
        tenant_key: None,
        is_bot: false,
    }
}

#[test]
fn group_trigger_classifier_only_accepts_current_bot_or_slash() {
    let bot = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bifrost".to_string()),
    };
    let ambient = group_event("m1", "c1", "u1", "hello", Vec::new(), 1);
    assert_eq!(
        classify_group_message(ambient.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::Ambient
    );

    let other_mention = ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_other".to_string()),
        name: Some("Other".to_string()),
        tenant_key: None,
        is_bot: false,
    };
    let other = group_event("m2", "c1", "u1", "@_user_1 hello", vec![other_mention], 2);
    assert_eq!(
        classify_group_message(other.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::Ambient
    );

    let mentioned = group_event(
        "m3",
        "c1",
        "u1",
        "@_user_1 inspect this",
        vec![bot_mention()],
        3,
    );
    assert_eq!(
        classify_group_message(mentioned.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: "inspect this".to_string(),
            command_prefix: None,
        }
    );

    let slash = group_event("m4", "c1", "u1", "/status", Vec::new(), 4);
    assert_eq!(
        classify_group_message(slash.message.as_ref().unwrap(), None, false),
        GroupMessageDisposition::SystemCommand {
            command: "/status".to_string(),
            reset_context: false,
        }
    );
    let cwd = group_event("m5", "c1", "u1", "/cwd /tmp", Vec::new(), 5);
    assert_eq!(
        classify_group_message(cwd.message.as_ref().unwrap(), None, false),
        GroupMessageDisposition::SystemCommand {
            command: "/cwd /tmp".to_string(),
            reset_context: false,
        }
    );
}

#[test]
fn ordinary_human_mentions_remain_ambient_context() {
    let bot = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bifrost".to_string()),
    };
    let human_mention = ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_alice".to_string()),
        name: Some("Alice".to_string()),
        tenant_key: None,
        is_bot: false,
    };
    let event = group_event(
        "human-mention",
        "group",
        "sender",
        "@_user_1 please review",
        vec![human_mention],
        1,
    );

    assert_eq!(
        classify_group_message(event.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::Ambient
    );
}

#[test]
fn addressed_slash_only_runs_for_the_mentioned_bot_while_unmentioned_is_broadcast() {
    let bot_a = FeishuBotIdentity {
        open_id: "ou_bot_a".to_string(),
        name: Some("Bot A".to_string()),
    };
    let bot_b = FeishuBotIdentity {
        open_id: "ou_bot_b".to_string(),
        name: Some("Bot B".to_string()),
    };
    let mention_a = ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_bot_a".to_string()),
        name: Some("Bot A".to_string()),
        tenant_key: None,
        is_bot: false,
    };
    let addressed = group_event(
        "addressed-status",
        "shared-chat",
        "u1",
        "@_user_1 /status",
        vec![mention_a],
        1,
    );

    assert_eq!(
        classify_group_message(addressed.message.as_ref().unwrap(), Some(&bot_a), false),
        GroupMessageDisposition::SystemCommand {
            command: "/status".to_string(),
            reset_context: false,
        }
    );
    assert_eq!(
        classify_group_message(addressed.message.as_ref().unwrap(), Some(&bot_b), false),
        GroupMessageDisposition::AddressedElsewhere
    );
    assert_eq!(
        classify_group_message(addressed.message.as_ref().unwrap(), None, false),
        GroupMessageDisposition::AddressedElsewhere,
        "an unresolved real Feishu mention must not execute a slash command"
    );

    let broadcast = group_event(
        "broadcast-status",
        "shared-chat",
        "u1",
        "/status",
        Vec::new(),
        2,
    );
    for identity in [&bot_a, &bot_b] {
        assert_eq!(
            classify_group_message(broadcast.message.as_ref().unwrap(), Some(identity), false),
            GroupMessageDisposition::SystemCommand {
                command: "/status".to_string(),
                reset_context: false,
            }
        );
    }

    let human_mention = ImMention {
        key: "@_user_2".to_string(),
        open_id: Some("ou_human".to_string()),
        name: Some("Alice".to_string()),
        tenant_key: None,
        is_bot: false,
    };
    let broadcast_with_human = group_event(
        "broadcast-queue-with-human",
        "shared-chat",
        "u1",
        "/q ask @_user_2 to review",
        vec![human_mention],
        3,
    );
    for identity in [&bot_a, &bot_b] {
        assert_eq!(
            classify_group_message(
                broadcast_with_human.message.as_ref().unwrap(),
                Some(identity),
                false,
            ),
            GroupMessageDisposition::AgentTrigger {
                kind: GroupTriggerKind::Queue,
                active_request: "ask @_user_2 to review".to_string(),
                command_prefix: Some("/q"),
            }
        );
    }
}

#[test]
fn addressed_agent_slashes_do_not_leak_to_unmentioned_bots() {
    let bot_a = FeishuBotIdentity {
        open_id: "ou_bot_a".to_string(),
        name: Some("Bot A".to_string()),
    };
    let bot_b = FeishuBotIdentity {
        open_id: "ou_bot_b".to_string(),
        name: Some("Bot B".to_string()),
    };
    let mention_b = ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_bot_b".to_string()),
        name: Some("Bot B".to_string()),
        tenant_key: None,
        is_bot: false,
    };

    for command in ["/g inspect this", "/q inspect later", "/review this"] {
        let event = group_event(
            command,
            "shared-chat",
            "u1",
            &format!("@_user_1 {command}"),
            vec![mention_b.clone()],
            3,
        );
        assert_eq!(
            classify_group_message(event.message.as_ref().unwrap(), Some(&bot_a), false),
            GroupMessageDisposition::AddressedElsewhere,
            "{command} must not be consumed by an unmentioned bot"
        );
        assert!(matches!(
            classify_group_message(event.message.as_ref().unwrap(), Some(&bot_b), false),
            GroupMessageDisposition::AgentTrigger { .. }
        ));
    }
}

#[test]
fn thread_query_commands_are_system_commands_and_follow_mention_routing() {
    let bot = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bot".to_string()),
    };
    for (index, command) in ["/q", "/pwd", "/runner"].into_iter().enumerate() {
        let broadcast = group_event(
            &format!("query-{index}"),
            "shared-chat",
            "u1",
            command,
            Vec::new(),
            index as u64,
        );
        assert_eq!(
            classify_group_message(broadcast.message.as_ref().unwrap(), Some(&bot), true),
            GroupMessageDisposition::SystemCommand {
                command: command.to_string(),
                reset_context: false,
            }
        );
    }

    let queued = group_event("queue", "shared-chat", "u1", "/q later", Vec::new(), 4);
    assert!(matches!(
        classify_group_message(queued.message.as_ref().unwrap(), Some(&bot), true),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Queue,
            ..
        }
    ));
}

#[test]
fn image_only_bot_mention_triggers_agent_instead_of_help() {
    let bot = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bifrost".to_string()),
    };
    let mut event = group_event("image", "c1", "u1", "@_user_1", vec![bot_mention()], 1);
    event.message.as_mut().unwrap().images = vec![ImImageAttachment {
        file_key: "img-1".to_string(),
        source: ImImageSource::MessageResource,
        mime_type: Some("image/png".to_string()),
        ..Default::default()
    }];

    assert_eq!(
        classify_group_message(event.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: "请理解这张图片，并根据图片内容回答。".to_string(),
            command_prefix: None,
        }
    );
}

#[test]
fn mention_only_reply_uses_quoted_message_instead_of_help() {
    let bot = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bifrost".to_string()),
    };
    let mut event = group_event("reply", "c1", "u1", "@_user_1", vec![bot_mention()], 1);
    event.message.as_mut().unwrap().parent_id = Some("quoted".to_string());

    assert_eq!(
        classify_group_message(event.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: String::new(),
            command_prefix: None,
        }
    );

    event.message.as_mut().unwrap().parent_id = None;
    assert_eq!(
        classify_group_message(event.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::SystemCommand {
            command: "/help".to_string(),
            reset_context: false,
        }
    );
}

#[test]
fn reply_that_mentions_a_human_remains_ambient() {
    let bot = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bifrost".to_string()),
    };
    let human_mention = ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_alice".to_string()),
        name: Some("Alice".to_string()),
        tenant_key: None,
        is_bot: false,
    };
    let mut event = group_event(
        "human-reply",
        "c1",
        "u1",
        "@_user_1 please review",
        vec![human_mention],
        1,
    );
    event.message.as_mut().unwrap().parent_id = Some("quoted".to_string());

    assert_eq!(
        classify_group_message(event.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::Ambient
    );
}

#[test]
fn mention_rendering_replaces_longer_placeholder_first() {
    let mentions = vec![
        ImMention {
            key: "@_user_1".to_string(),
            open_id: Some("ou_one".to_string()),
            name: Some("One".to_string()),
            tenant_key: None,
            is_bot: false,
        },
        ImMention {
            key: "@_user_10".to_string(),
            open_id: Some("ou_ten".to_string()),
            name: Some("Ten".to_string()),
            tenant_key: None,
            is_bot: false,
        },
    ];

    assert_eq!(
        render_message_mentions("@_user_10 and @_user_1", &mentions),
        "<at id=ou_ten>Ten</at> and <at id=ou_one>One</at>"
    );
}

#[test]
fn chat_name_lookup_backoff_throttles_failures_and_clears_on_success() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let event = group_event("m1", "c1", "u1", "hello", Vec::new(), 1);
    store.record_event(&event, "event").unwrap();

    assert!(store.begin_chat_name_lookup("feishu-main", "c1", 1_000));
    assert!(!store.begin_chat_name_lookup("feishu-main", "c1", 1_001));
    assert!(store.begin_chat_name_lookup("feishu-main", "c1", 61_000));
    assert!(store
        .set_chat_name("feishu-main", "c1", "Engineering", 61_001)
        .unwrap());
    assert!(store.begin_chat_name_lookup("feishu-main", "c1", 61_002));
}

#[test]
fn slash_classification_matches_direct_message_command_boundaries() {
    let model_fallbacks = [
        "/help extra",
        "/clear extra",
        "/reset extra",
        "/CWD /tmp",
        "/rq 1",
    ];
    for (index, text) in model_fallbacks.into_iter().enumerate() {
        let event = group_event(
            &format!("model-{index}"),
            "c1",
            "u1",
            text,
            Vec::new(),
            index as u64,
        );
        assert_eq!(
            classify_group_message(event.message.as_ref().unwrap(), None, false),
            GroupMessageDisposition::AgentTrigger {
                kind: GroupTriggerKind::Slash,
                active_request: text.to_string(),
                command_prefix: None,
            },
            "{text} should follow the direct-message model fallback"
        );
    }

    let busy_remove = group_event("busy-rq", "c1", "u1", "/rq 1", Vec::new(), 9);
    assert_eq!(
        classify_group_message(busy_remove.message.as_ref().unwrap(), None, true),
        GroupMessageDisposition::SystemCommand {
            command: "/rq 1".to_string(),
            reset_context: false,
        }
    );

    for text in [
        "/Runner Codex",
        "/models extra",
        "/effort invalid",
        "/fast",
        "/fast off",
        "/fast invalid",
    ] {
        let event = group_event(text, "c1", "u1", text, Vec::new(), 10);
        assert_eq!(
            classify_group_message(event.message.as_ref().unwrap(), None, false),
            GroupMessageDisposition::SystemCommand {
                command: text.to_string(),
                reset_context: false,
            },
            "{text} should use the direct-message command/error path"
        );
    }
}

#[test]
fn same_group_multiple_bots_only_trigger_the_matching_provider_identity() {
    let bot_a = FeishuBotIdentity {
        open_id: "ou_bot_a".to_string(),
        name: Some("Shared Bot Name".to_string()),
    };
    let bot_b = FeishuBotIdentity {
        open_id: "ou_bot_b".to_string(),
        name: Some("Shared Bot Name".to_string()),
    };
    let mention_b = ImMention {
        key: "@_user_1".to_string(),
        open_id: Some("ou_bot_b".to_string()),
        name: Some("Shared Bot Name".to_string()),
        tenant_key: None,
        is_bot: true,
    };
    let event = group_event(
        "multi-bot",
        "shared-chat",
        "u1",
        "@_user_1 only bot b should answer",
        vec![mention_b],
        11,
    );

    assert_eq!(
        classify_group_message(event.message.as_ref().unwrap(), Some(&bot_a), false),
        GroupMessageDisposition::AddressedElsewhere
    );
    assert_eq!(
        classify_group_message(event.message.as_ref().unwrap(), Some(&bot_b), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: "only bot b should answer".to_string(),
            command_prefix: None,
        }
    );
    assert_ne!(
        build_group_session_key("provider-a", "shared-chat"),
        build_group_session_key("provider-b", "shared-chat")
    );
}

#[test]
fn one_message_mentioning_multiple_bots_triggers_each_matching_identity() {
    let bot_a = FeishuBotIdentity {
        open_id: "ou_bot_a".to_string(),
        name: Some("Bot A".to_string()),
    };
    let bot_b = FeishuBotIdentity {
        open_id: "ou_bot_b".to_string(),
        name: Some("Bot B".to_string()),
    };
    let mentions = vec![
        ImMention {
            key: "@_user_1".to_string(),
            open_id: Some("ou_bot_a".to_string()),
            name: Some("Bot A".to_string()),
            tenant_key: None,
            is_bot: false,
        },
        ImMention {
            key: "@_user_2".to_string(),
            open_id: Some("ou_bot_b".to_string()),
            name: Some("Bot B".to_string()),
            tenant_key: None,
            is_bot: false,
        },
    ];
    let event = group_event(
        "multi-bot-shared",
        "shared-chat",
        "u1",
        "@_user_1 @_user_2 compare the two plans",
        mentions,
        12,
    );
    let message = event.message.as_ref().unwrap();

    assert!(message_mentions_current_bot(message, Some(&bot_a)));
    assert!(message_mentions_current_bot(message, Some(&bot_b)));
    assert_eq!(
        classify_group_message(message, Some(&bot_a), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: "@_user_2 compare the two plans".to_string(),
            command_prefix: None,
        }
    );
    assert_eq!(
        classify_group_message(message, Some(&bot_b), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: "@_user_1 compare the two plans".to_string(),
            command_prefix: None,
        }
    );
}

#[test]
fn created_feishu_group_results_are_persisted_by_source_message() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let record = super::CreatedFeishuGroupRecord {
        provider_id: "feishu-main".to_string(),
        source_message_id: "om_new_group".to_string(),
        group_name: "发布讨论".to_string(),
        chat_id: "oc_created".to_string(),
        owner_open_id: "ou_owner".to_string(),
        created_at: 42,
    };
    store.save_created_feishu_group(&record).unwrap();

    let reloaded = ImGroupContextStore::new(temp.path());
    assert_eq!(
        reloaded
            .created_feishu_group("feishu-main", "om_new_group")
            .unwrap(),
        Some(record)
    );
    assert_eq!(
        reloaded
            .created_feishu_group("other", "om_new_group")
            .unwrap(),
        None
    );
}

#[test]
fn feishu_sender_at_uses_empty_label_fallback_and_escapes_markup() {
    assert_eq!(
        feishu_sender_at("ou_alice", Some("Alice")),
        "<at id=ou_alice>Alice</at>"
    );
    assert_eq!(
        feishu_sender_at("ou_<unsafe>", Some("A&B")),
        "<at id=ou_&lt;unsafe&gt;>A&amp;B</at>"
    );
    assert_eq!(
        feishu_sender_at("ou_unknown", None),
        "<at id=ou_unknown></at>"
    );
}

#[test]
fn group_store_freezes_non_overlapping_incremental_turns() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let first = group_event("m1", "c1", "u1", "first context", Vec::new(), 1);
    let second = group_event("m2", "c1", "u2", "second context", Vec::new(), 2);
    let trigger = group_event("m3", "c1", "u1", "@_user_1 do it", vec![bot_mention()], 3);
    store.record_event(&first, "websocket").unwrap();
    store.record_event(&second, "websocket").unwrap();
    store.record_event(&trigger, "websocket").unwrap();
    assert!(store
        .set_chat_name("feishu-main", "c1", "发布讨论群", 3)
        .unwrap());
    let turn = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "do it")
        .unwrap();
    assert_eq!(turn.message_count, 3);
    assert!(turn.prompt.contains("first context"));
    assert!(turn.prompt.contains("second context"));
    assert!(turn.prompt.contains("群名称：发布讨论群"));
    assert!(turn.prompt.contains("群 ID：c1"));
    assert!(turn.prompt.contains("<at id=u1></at>：do it"));
    assert_eq!(turn.prompt.matches("do it").count(), 1);
    for internal_field in [
        "provider_id",
        "session_key",
        "message_id",
        "sender_open_id",
        "attachment_count",
    ] {
        assert!(!turn.prompt.contains(internal_field), "{internal_field}");
    }

    let status = group_event("m4", "c1", "u2", "@_all /status", Vec::new(), 4);
    let mut next_context = group_event("m5", "c1", "u2", "new context", Vec::new(), 5);
    next_context.message.as_mut().unwrap().images.push(
        crate::im_gateway::types::ImImageAttachment {
            file_key: "img_1".to_string(),
            ..Default::default()
        },
    );
    let next_trigger = group_event(
        "m6",
        "c1",
        "u1",
        "@_user_1 continue",
        vec![bot_mention()],
        6,
    );
    store.record_event(&status, "websocket").unwrap();
    store.record_event(&next_context, "websocket").unwrap();
    store.record_event(&next_trigger, "websocket").unwrap();
    let next = store
        .prepare_turn(&next_trigger, GroupTriggerKind::Mention, "continue")
        .unwrap();
    assert_eq!(next.message_count, 3);
    assert!(!next.prompt.contains("first context"));
    assert!(!next.prompt.contains("/status"));
    assert!(next.prompt.contains("new context"));
    assert!(next.prompt.contains("new context [附件 1 个]"));
    assert!(next.prompt.contains("<at id=u1></at>：continue"));
    assert!(!next.prompt.contains("群名称："));
    assert!(!next.prompt.contains("群 ID："));
}

#[test]
fn quoted_message_before_cursor_is_loaded_as_the_main_input() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let quoted = group_event(
        "quoted-old",
        "c1",
        "u2",
        "请检查这个发布方案",
        Vec::new(),
        1,
    );
    let first_trigger = group_event(
        "first-trigger",
        "c1",
        "u1",
        "@_user_1 first",
        vec![bot_mention()],
        2,
    );
    store.record_event(&quoted, "event").unwrap();
    store.record_event(&first_trigger, "event").unwrap();
    store
        .prepare_turn(&first_trigger, GroupTriggerKind::Mention, "first")
        .unwrap();

    let mut reply = group_event(
        "reply-trigger",
        "c1",
        "u1",
        "@_user_1",
        vec![bot_mention()],
        3,
    );
    reply.message.as_mut().unwrap().parent_id = Some("quoted-old".to_string());
    store.record_event(&reply, "event").unwrap();
    let turn = store
        .prepare_turn(&reply, GroupTriggerKind::Mention, "")
        .unwrap();

    assert_eq!(turn.message_count, 1);
    assert!(turn.prompt.contains("本轮主要处理对象（来自被引用消息）"));
    assert!(turn.prompt.contains("<at id=u2></at>：请检查这个发布方案"));
    assert_eq!(turn.prompt.matches("请检查这个发布方案").count(), 1);
    assert!(turn
        .prompt
        .contains("当前用户未附加文字；请直接理解并回应上述被引用消息"));
    assert!(!turn.prompt.contains("/help"));
}

#[test]
fn quoted_message_in_current_range_is_not_duplicated_as_background() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let quoted = group_event("quoted", "c1", "u2", "需要处理的内容", Vec::new(), 1);
    let background = group_event("background", "c1", "u3", "其他背景", Vec::new(), 2);
    let mut reply = group_event(
        "reply",
        "c1",
        "u1",
        "@_user_1 请执行它",
        vec![bot_mention()],
        3,
    );
    reply.message.as_mut().unwrap().parent_id = Some("quoted".to_string());
    for event in [&quoted, &background, &reply] {
        store.record_event(event, "event").unwrap();
    }

    let turn = store
        .prepare_turn(&reply, GroupTriggerKind::Mention, "请执行它")
        .unwrap();
    assert!(turn.prompt.contains("其他背景"));
    assert_eq!(turn.prompt.matches("需要处理的内容").count(), 1);
    assert!(turn
        .prompt
        .contains("当前用户指令：\n<at id=u1></at>：请执行它"));
}

#[test]
fn quoted_message_uses_immediate_parent_instead_of_thread_root() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let root = group_event("root", "c1", "u2", "话题根消息", Vec::new(), 1);
    let parent = group_event("parent", "c1", "u3", "直接引用的上一层消息", Vec::new(), 2);
    let mut reply = group_event("reply", "c1", "u1", "@_user_1", vec![bot_mention()], 3);
    let message = reply.message.as_mut().unwrap();
    message.root_id = Some("root".to_string());
    message.parent_id = Some("parent".to_string());
    for event in [&root, &parent, &reply] {
        store.record_event(event, "event").unwrap();
    }

    let turn = store
        .prepare_turn(&reply, GroupTriggerKind::Mention, "")
        .unwrap();
    assert!(turn
        .prompt
        .contains("本轮主要处理对象（来自被引用消息）：\n<at id=u3></at>：直接引用的上一层消息"));
    assert!(!turn
        .prompt
        .contains("本轮主要处理对象（来自被引用消息）：\n<at id=u2></at>：话题根消息"));
}

#[test]
fn quoted_message_lookup_never_crosses_chat_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let foreign = group_event(
        "foreign-message",
        "other-chat",
        "u2",
        "另一个群的秘密内容",
        Vec::new(),
        1,
    );
    let mut reply = group_event("reply", "c1", "u1", "@_user_1", vec![bot_mention()], 2);
    reply.message.as_mut().unwrap().parent_id = Some("foreign-message".to_string());
    store.record_event(&foreign, "event").unwrap();
    store.record_event(&reply, "event").unwrap();

    let turn = store
        .prepare_turn(&reply, GroupTriggerKind::Mention, "")
        .unwrap();
    assert!(!turn.prompt.contains("另一个群的秘密内容"));
    assert!(turn.prompt.contains("不在当前机器人的本地群消息账本中"));
    assert!(turn.prompt.contains("请用户重新发送或补充内容"));
    assert!(!turn.prompt.contains("foreign-message"));
    assert!(turn.quoted_message_missing);
}

#[test]
fn group_store_deduplicates_messages_and_triggers() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let trigger = group_event("m1", "c1", "u1", "@_user_1 run", vec![bot_mention()], 1);
    assert_eq!(store.record_event(&trigger, "websocket").unwrap(), 1);
    assert_eq!(store.record_event(&trigger, "websocket").unwrap(), 1);
    assert_eq!(store.message_count("feishu-main", "c1").unwrap(), 1);
    let first = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "run")
        .unwrap();
    assert!(!first.duplicate);
    let duplicate = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "run")
        .unwrap();
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.turn_id, first.turn_id);
}

#[test]
fn released_undispatched_turn_is_included_in_next_trigger() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let first = group_event(
        "m1",
        "c1",
        "u1",
        "context before disabled run",
        Vec::new(),
        1,
    );
    let trigger = group_event(
        "m2",
        "c1",
        "u1",
        "@_user_1 first try",
        vec![bot_mention()],
        2,
    );
    store.record_event(&first, "websocket").unwrap();
    store.record_event(&trigger, "websocket").unwrap();
    let prepared = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "first try")
        .unwrap();
    assert!(store
        .release_turn(&prepared.turn_id, "agent disabled", 3)
        .unwrap());

    let retry = group_event("m3", "c1", "u1", "@_user_1 retry", vec![bot_mention()], 4);
    store.record_event(&retry, "websocket").unwrap();
    let retry_turn = store
        .prepare_turn(&retry, GroupTriggerKind::Mention, "retry")
        .unwrap();
    assert_eq!(retry_turn.message_count, 3);
    assert!(retry_turn.prompt.contains("context before disabled run"));
    assert!(retry_turn.prompt.contains("first try"));
}

#[test]
fn group_work_directories_are_isolated_by_session() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    for (message_id, chat_id) in [("m1", "c1"), ("m2", "c2")] {
        let event = group_event(message_id, chat_id, "u1", "ambient", Vec::new(), 1);
        store.record_event(&event, "websocket").unwrap();
    }
    let first = build_group_session_key("feishu-main", "c1");
    let second = build_group_session_key("feishu-main", "c2");
    assert!(store
        .set_work_dir_by_session(&first, "/workspace/one")
        .unwrap());
    assert!(store
        .set_work_dir_by_session(&second, "/workspace/two")
        .unwrap());
    assert_eq!(
        store.work_dir_by_session(&first).unwrap(),
        Some(PathBuf::from("/workspace/one"))
    );
    assert_eq!(
        store.work_dir_by_session(&second).unwrap(),
        Some(PathBuf::from("/workspace/two"))
    );
    assert!(store.set_runner_id_by_session(&first, "codex-a").unwrap());
    assert!(store.set_runner_id_by_session(&second, "codex-b").unwrap());
    assert_eq!(
        store.runner_id_by_session(&first).unwrap().as_deref(),
        Some("codex-a")
    );
    assert_eq!(
        store.runner_id_by_session(&second).unwrap().as_deref(),
        Some("codex-b")
    );
}

#[test]
fn group_store_turn_lifecycle_and_baseline_are_persisted() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    assert_eq!(
        store.file_path(),
        temp.path().join("admin").join(STORE_FILENAME)
    );
    assert_eq!(store.chat_name("missing", "missing").unwrap(), None);
    assert_eq!(store.work_dir_by_session("missing").unwrap(), None);
    assert_eq!(store.runner_id_by_session("missing").unwrap(), None);
    assert!(!store
        .set_work_dir_by_session("missing", "/tmp/missing")
        .unwrap());
    assert!(!store
        .set_runner_id_by_session("missing", "missing-runner")
        .unwrap());
    assert!(!store.set_chat_name("missing", "missing", " ", 1).unwrap());
    assert!(store.mark_turn_dispatched("missing", 1).is_err());
    assert!(store.mark_turn_failed("missing", "boom", 1).is_err());
    assert!(store.mark_turn_completed("missing", 1).is_err());
    assert!(store.release_turn("missing", "boom", 1).is_err());

    let ambient = group_event("m1", "c1", "u1", "ambient", Vec::new(), 1);
    let first_trigger = group_event("m2", "c1", "u1", "/g inspect", Vec::new(), 2);
    store.record_event(&ambient, "event").unwrap();
    store.record_event(&first_trigger, "event").unwrap();
    let first = store
        .prepare_turn(&first_trigger, GroupTriggerKind::Guide, "inspect")
        .unwrap();
    assert_eq!(
        first.delivery_message(Some("/g")),
        format!("/g {}", first.prompt)
    );
    assert_eq!(first.delivery_message(None), first.prompt);
    store.mark_turn_dispatched(&first.turn_id, 3).unwrap();
    store.mark_turn_failed(&first.turn_id, "retry", 4).unwrap();

    let second_trigger = group_event("m3", "c1", "u1", "/q continue", Vec::new(), 5);
    store.record_event(&second_trigger, "event").unwrap();
    let second = store
        .prepare_turn(&second_trigger, GroupTriggerKind::Queue, "continue")
        .unwrap();
    assert!(!store.release_turn(&first.turn_id, "superseded", 6).unwrap());
    assert!(store
        .release_turn(&second.turn_id, "agent disabled", 7)
        .unwrap());

    let final_trigger = group_event("m4", "c1", "u1", "/custom", Vec::new(), 8);
    store.record_event(&final_trigger, "event").unwrap();
    let final_turn = store
        .prepare_turn(&final_trigger, GroupTriggerKind::Slash, "/custom")
        .unwrap();
    store.mark_turn_completed(&final_turn.turn_id, 9).unwrap();

    let reset = group_event("m5", "c1", "u1", "/clear", Vec::new(), 10);
    store.record_event(&reset, "event").unwrap();
    store.advance_context_baseline(&reset).unwrap();
    let after_reset = group_event("m6", "c1", "u1", "@_user_1 after", vec![bot_mention()], 11);
    store.record_event(&after_reset, "event").unwrap();
    let after = store
        .prepare_turn(&after_reset, GroupTriggerKind::Mention, "after")
        .unwrap();
    assert_eq!(after.message_count, 1);
    assert!(!after.prompt.contains("/clear"));
}

#[test]
fn group_store_rejects_stale_and_oversized_ranges_without_advancing_cursor() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let old = group_event("old", "stale", "u1", "old", Vec::new(), 1);
    let trigger = group_event("trigger", "stale", "u1", "run", Vec::new(), 2);
    store.record_event(&old, "event").unwrap();
    store.record_event(&trigger, "event").unwrap();
    store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "run")
        .unwrap();
    let stale_error = store
        .prepare_turn(&old, GroupTriggerKind::Mention, "old")
        .unwrap_err();
    assert!(stale_error.contains("is not after cursor"));

    for index in 0..=MAX_INLINE_GROUP_MESSAGES {
        let event = group_event(
            &format!("many-{index}"),
            "many",
            "u1",
            "context",
            Vec::new(),
            index as u64 + 10,
        );
        store.record_event(&event, "event").unwrap();
    }
    let too_many = group_event("many-trigger", "many", "u1", "run", Vec::new(), 1_000);
    store.record_event(&too_many, "event").unwrap();
    let count_error = store
        .prepare_turn(&too_many, GroupTriggerKind::Mention, "run")
        .unwrap_err();
    assert!(count_error.contains("超过当前单次上限"));

    let huge = "x".repeat(MAX_INLINE_GROUP_CONTEXT_BYTES + 1);
    let huge_context = group_event("huge", "bytes", "u1", &huge, Vec::new(), 2_000);
    let huge_trigger = group_event("huge-trigger", "bytes", "u1", "run", Vec::new(), 2_001);
    store.record_event(&huge_context, "event").unwrap();
    store.record_event(&huge_trigger, "event").unwrap();
    let bytes_error = store
        .prepare_turn(&huge_trigger, GroupTriggerKind::Mention, "run")
        .unwrap_err();
    assert!(bytes_error.contains("字节"));
}

#[test]
fn prepare_turn_propagates_group_range_query_errors() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let trigger = group_event("broken-range", "c1", "u1", "run", Vec::new(), 1);
    store.record_event(&trigger, "event").unwrap();
    {
        let connection = store.connection.lock();
        connection
            .execute_batch(
                "DROP TABLE im_group_messages;
                 CREATE TABLE im_group_messages (
                    seq INTEGER PRIMARY KEY,
                    provider_id TEXT NOT NULL,
                    chat_id TEXT NOT NULL,
                    message_id TEXT NOT NULL
                 );
                 INSERT INTO im_group_messages (seq, provider_id, chat_id, message_id)
                 VALUES (1, 'feishu-main', 'c1', 'broken-range');",
            )
            .unwrap();
    }

    let error = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "run")
        .unwrap_err();
    assert!(
        error.contains("prepare group context range query"),
        "{error}"
    );
}

#[test]
fn prepare_turn_rejects_a_trigger_missing_from_the_selected_chat_range() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let trigger = group_event("moved-trigger", "c1", "u1", "run", Vec::new(), 1);
    store.record_event(&trigger, "event").unwrap();
    store
        .connection
        .lock()
        .execute(
            "UPDATE im_group_messages SET chat_id = 'other-chat' WHERE message_id = 'moved-trigger'",
            [],
        )
        .unwrap();

    let error = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "run")
        .unwrap_err();
    assert_eq!(error, "trigger message missing from selected group context");
}

#[test]
fn schema_init_reports_non_duplicate_runner_migration_errors() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch("CREATE VIEW im_group_bindings AS SELECT 1 AS runner_id;")
        .unwrap();

    let error = init_schema(&connection).unwrap_err();
    assert!(error.contains("migrate group runner binding"), "{error}");
}

#[test]
fn group_prompt_renders_mentions_attachments_and_empty_content_safely() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let mut attachment = group_event("a1", "render", "u1", "", Vec::new(), 1);
    attachment
        .message
        .as_mut()
        .unwrap()
        .images
        .push(crate::im_gateway::types::ImImageAttachment {
            file_key: "img-1".to_string(),
            source: crate::im_gateway::types::ImImageSource::MessageResource,
            ..Default::default()
        });
    attachment
        .message
        .as_mut()
        .unwrap()
        .files
        .push(crate::im_gateway::types::ImFileAttachment {
            file_key: "file-1".to_string(),
            name: Some("report.md".to_string()),
            mime_type: Some("text/markdown".to_string()),
            size_bytes: Some(12),
            data_base64: None,
            download_url: None,
            ..Default::default()
        });
    let empty = group_event("a2", "render", "u2", "", Vec::new(), 2);
    let mentions = vec![
        ImMention {
            key: "".to_string(),
            open_id: Some("ignored".to_string()),
            name: None,
            tenant_key: None,
            is_bot: false,
        },
        ImMention {
            key: "@missing".to_string(),
            open_id: None,
            name: Some("Missing".to_string()),
            tenant_key: None,
            is_bot: false,
        },
        ImMention {
            key: "@alice".to_string(),
            open_id: Some("ou_alice".to_string()),
            name: Some("Alice".to_string()),
            tenant_key: None,
            is_bot: false,
        },
    ];
    let mention_context = group_event("a3", "render", "u3", "@missing and @alice", mentions, 3);
    let trigger = group_event("a4", "render", "u4", "run", Vec::new(), 4);
    for event in [&attachment, &empty, &mention_context, &trigger] {
        store.record_event(event, "event").unwrap();
    }
    let turn = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "run")
        .unwrap();
    assert!(turn.prompt.contains("[附件 2 个]"));
    assert!(!turn.prompt.contains("<at id=u2></at>："));
    assert!(turn
        .prompt
        .contains("@missing and <at id=ou_alice>Alice</at>"));

    let bot_by_name = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bifrost".to_string()),
    };
    let name_only_mention = ImMention {
        key: "@name".to_string(),
        open_id: None,
        name: Some("Bifrost".to_string()),
        tenant_key: None,
        is_bot: false,
    };
    let name_only = group_event(
        "name-only",
        "render",
        "u1",
        "@name",
        vec![name_only_mention],
        5,
    );
    assert_eq!(
        classify_group_message(
            name_only.message.as_ref().unwrap(),
            Some(&bot_by_name),
            false
        ),
        GroupMessageDisposition::SystemCommand {
            command: "/help".to_string(),
            reset_context: false,
        }
    );
    assert!(matches!(
        classify_group_message(
            group_event("guide", "render", "u1", "/g go", Vec::new(), 6)
                .message
                .as_ref()
                .unwrap(),
            None,
            false
        ),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Guide,
            ..
        }
    ));
    assert!(matches!(
        classify_group_message(
            group_event("queue", "render", "u1", "/q later", Vec::new(), 7)
                .message
                .as_ref()
                .unwrap(),
            None,
            false
        ),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Queue,
            ..
        }
    ));
}

#[test]
fn feishu_p2p_chat_cache_and_welcome_cooldown_persist_and_enforce_24h_window() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());

    // Empty inputs are safe no-ops
    store
        .upsert_feishu_p2p_chat("feishu-main", "", "oc_1", 100)
        .unwrap();
    assert_eq!(store.feishu_p2p_chat_id("feishu-main", "").unwrap(), None);

    // Persist and overwrite p2p_chat_id
    store
        .upsert_feishu_p2p_chat("feishu-main", "ou_owner", "oc_p2p_old", 1_000)
        .unwrap();
    assert_eq!(
        store
            .feishu_p2p_chat_id("feishu-main", "ou_owner")
            .unwrap()
            .as_deref(),
        Some("oc_p2p_old")
    );
    store
        .upsert_feishu_p2p_chat("feishu-main", "ou_owner", "oc_p2p_new", 2_000)
        .unwrap();
    assert_eq!(
        store
            .feishu_p2p_chat_id("feishu-main", "ou_owner")
            .unwrap()
            .as_deref(),
        Some("oc_p2p_new")
    );

    // Welcome cooldown: first claim succeeds, repeat within 24h fails, after 24h succeeds
    let day_ms = 24 * 60 * 60 * 1000;
    assert!(store
        .try_claim_welcome_cooldown("feishu-main", "oc_p2p_new", "ou_owner", day_ms, 10_000)
        .unwrap());
    assert_eq!(
        store
            .feishu_welcome_last_sent_at("feishu-main", "oc_p2p_new", "ou_owner")
            .unwrap(),
        Some(10_000)
    );
    assert!(!store
        .try_claim_welcome_cooldown(
            "feishu-main",
            "oc_p2p_new",
            "ou_owner",
            day_ms,
            10_000 + day_ms - 1
        )
        .unwrap());
    // Different user in same chat is independent
    assert!(store
        .try_claim_welcome_cooldown("feishu-main", "oc_p2p_new", "ou_other", day_ms, 15_000)
        .unwrap());
    // Same user after 24h succeeds again
    assert!(store
        .try_claim_welcome_cooldown(
            "feishu-main",
            "oc_p2p_new",
            "ou_owner",
            day_ms,
            10_000 + day_ms
        )
        .unwrap());
}

#[test]
fn referenced_attachments_are_rebuilt_from_persisted_message_content() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    assert!(store
        .referenced_attachments_for_trigger("feishu-main", "missing")
        .unwrap()
        .is_none());
    let mut quoted = group_event("quoted-file", "quoted", "u1", "", Vec::new(), 1);
    let quoted_message = quoted.message.as_mut().unwrap();
    quoted_message.raw_type = Some("file".to_string());
    quoted_message.raw_content = Some(serde_json::json!({
        "file_key": "file_v3_persisted",
        "file_name": "persisted.md",
        "mime_type": "text/markdown",
        "file_size": 14
    }));
    quoted_message.files.clear();

    let mut trigger = group_event(
        "trigger",
        "quoted",
        "u2",
        "@_user_1",
        vec![bot_mention()],
        2,
    );
    trigger.message.as_mut().unwrap().parent_id = Some("quoted-file".to_string());
    store.record_event(&quoted, "feishu_message_api").unwrap();
    store.record_event(&trigger, "event").unwrap();

    let attachments = store
        .referenced_attachments_for_trigger("feishu-main", "trigger")
        .unwrap()
        .expect("persisted quoted attachment metadata");
    assert_eq!(attachments.message_id, "quoted-file");
    assert!(attachments.images.is_empty());
    assert_eq!(attachments.files.len(), 1);
    assert_eq!(attachments.files[0].file_key, "file_v3_persisted");
    assert_eq!(attachments.files[0].name.as_deref(), Some("persisted.md"));

    // Fetched-only records are excluded from ambient group context, but when the
    // real inbound receive event later arrives for the same message_id, its source
    // is promoted so it is no longer excluded from subsequent turns or trigger lookup.
    let fetched_only = group_event(
        "fetched-only-msg",
        "promote-chat",
        "u1",
        "fetched only secret",
        Vec::new(),
        10,
    );
    store
        .record_event(&fetched_only, "feishu_message_api")
        .unwrap();
    let fetched_then_inbound = group_event(
        "late-inbound",
        "promote-chat",
        "u1",
        "late root",
        Vec::new(),
        11,
    );
    store
        .record_event(&fetched_then_inbound, "feishu_message_api")
        .unwrap();
    let real_inbound = group_event(
        "late-inbound",
        "promote-chat",
        "u1",
        "late root",
        Vec::new(),
        12,
    );
    store.record_event(&real_inbound, "websocket").unwrap();
    let stored_source: String = store
        .connection
        .lock()
        .query_row(
            "SELECT source FROM im_group_messages WHERE provider_id = 'feishu-main' AND message_id = 'late-inbound'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored_source, "websocket");
    let next_trigger = group_event(
        "trig-2",
        "promote-chat",
        "u2",
        "@_user_1 after",
        vec![bot_mention()],
        13,
    );
    store.record_event(&next_trigger, "websocket").unwrap();
    let turn_after = store
        .prepare_turn(&next_trigger, GroupTriggerKind::Mention, "after")
        .unwrap();
    assert!(!turn_after.prompt.contains("fetched only secret"));
    assert!(turn_after.prompt.contains("late root"));

    // A fetched-first message promoted by a real inbound trigger also succeeds in `prepare_turn`.
    let fetched_trigger = group_event(
        "late-trigger",
        "promote-chat-2",
        "u1",
        "@_user_1 run me",
        vec![bot_mention()],
        14,
    );
    store
        .record_event(&fetched_trigger, "feishu_message_api")
        .unwrap();
    store.record_event(&fetched_trigger, "websocket").unwrap();
    let promoted_turn = store
        .prepare_turn(&fetched_trigger, GroupTriggerKind::Mention, "run me")
        .unwrap();
    assert!(promoted_turn.prompt.contains("run me"));

    store
        .connection
        .lock()
        .execute(
            "UPDATE im_group_messages SET content_json = 'not-json' WHERE message_id = 'quoted-file'",
            [],
        )
        .unwrap();
    assert!(store
        .referenced_attachments_for_trigger("feishu-main", "trigger")
        .unwrap()
        .is_none());
}

#[test]
fn group_store_rejects_non_group_and_missing_message_events() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let mut direct = group_event("direct", "c1", "u1", "hi", Vec::new(), 1);
    direct.source.chat_type = Some("p2p".to_string());
    assert!(store.record_event(&direct, "event").is_err());

    let mut missing = group_event("missing", "c1", "u1", "hi", Vec::new(), 2);
    missing.message = None;
    assert!(store.record_event(&missing, "event").is_err());

    let mut event_id_fallback = group_event("fallback", "c1", "u1", "hi", Vec::new(), 3);
    event_id_fallback.source.message_id = None;
    assert_eq!(store.record_event(&event_id_fallback, "event").unwrap(), 1);
}

#[test]
fn feishu_thread_parts_rejects_empty_thread_id() {
    let mut event = group_event("empty-thread", "c1", "u1", "hi", Vec::new(), 1);
    let message = event.message.as_mut().unwrap();
    message.thread_id = Some("   ".to_string());
    message.root_id = Some("root-message".to_string());

    assert_eq!(feishu_thread_parts(&event), None);
}

#[test]
fn group_binding_can_be_resolved_from_canonical_session_key() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let event = group_event("binding", "oc_bound", "u1", "hello", Vec::new(), 1);
    store.record_event(&event, "event").unwrap();
    assert!(store
        .set_chat_name("feishu-main", "oc_bound", "Bound Team", 2)
        .unwrap());

    let binding = store
        .binding_by_session(&build_group_session_key("feishu-main", "oc_bound"))
        .unwrap()
        .expect("binding");
    assert_eq!(binding.provider_id, "feishu-main");
    assert_eq!(binding.chat_id, "oc_bound");
    assert_eq!(binding.chat_name.as_deref(), Some("Bound Team"));
    assert!(store
        .binding_by_session("admin-chat-unbound")
        .unwrap()
        .is_none());
}

#[test]
fn feishu_thread_session_and_prompt_are_isolated() {
    assert_eq!(
        build_group_thread_session_key("provider-a", "chat-a", "thread-a"),
        "im:provider-a:group:chat-a:thread:thread-a"
    );
    let prompt = build_feishu_thread_prompt(
        "ou_root",
        Some("Root"),
        "root body",
        "ou_current",
        Some("Current"),
        "current body",
    );
    assert_eq!(prompt.matches("root body").count(), 1);
    assert_eq!(prompt.matches("current body").count(), 1);
    assert!(!prompt.contains("群聊背景"));
}

#[test]
fn feishu_anchor_and_thread_binding_are_provider_scoped_and_idempotent() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let anchor = FeishuMessageAnchor {
        provider_id: "provider-a".to_string(),
        chat_id: "chat-a".to_string(),
        message_id: "card-a".to_string(),
        source_session_key: "source-a".to_string(),
        run_id: Some("run-a".to_string()),
        runner_id: "Codex".to_string(),
        adapter: "codex".to_string(),
        transport: "app_server".to_string(),
        external_thread_id: Some("external-a".to_string()),
        external_turn_id: Some("turn-a".to_string()),
        checkpoint_thread_id: None,
        status: "ready".to_string(),
    };
    store.upsert_feishu_message_anchor(&anchor, 1).unwrap();
    assert_eq!(
        store.feishu_message_anchor("provider-a", "card-a").unwrap(),
        Some(anchor)
    );
    assert!(store
        .feishu_message_anchor("provider-b", "card-a")
        .unwrap()
        .is_none());

    let binding = FeishuThreadBinding {
        provider_id: "provider-a".to_string(),
        chat_id: "chat-a".to_string(),
        feishu_thread_id: "topic-a".to_string(),
        root_message_id: "card-a".to_string(),
        derived_session_key: build_group_thread_session_key("provider-a", "chat-a", "topic-a"),
        source_kind: "local_checkpoint".to_string(),
        source_message_id: "card-a".to_string(),
        source_adapter: Some("codex".to_string()),
        source_thread_id: Some("external-a".to_string()),
        source_turn_id: Some("turn-a".to_string()),
        trigger_message_id: "trigger-a".to_string(),
        initial_message: "start".to_string(),
        fallback_message: Some("root + start".to_string()),
        initial_event_json: None,
        state: "initializing".to_string(),
        auto_follow: None,
        last_bot_active_at: None,
        last_observed_seq: 0,
    };
    assert_eq!(
        store.claim_feishu_thread_binding(&binding, 2).unwrap(),
        binding
    );
    let conflicting = FeishuThreadBinding {
        derived_session_key: "wrong-session".to_string(),
        ..binding.clone()
    };
    assert_eq!(
        store.claim_feishu_thread_binding(&conflicting, 3).unwrap(),
        binding
    );
}

#[test]
fn pending_thread_recovery_is_process_safe_and_released_per_loop() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let binding = FeishuThreadBinding {
        provider_id: "provider-a".to_string(),
        chat_id: "chat-a".to_string(),
        feishu_thread_id: "topic-a".to_string(),
        root_message_id: "card-a".to_string(),
        derived_session_key: build_group_thread_session_key("provider-a", "chat-a", "topic-a"),
        source_kind: "local_checkpoint".to_string(),
        source_message_id: "card-a".to_string(),
        source_adapter: Some("codex".to_string()),
        source_thread_id: Some("thread-a".to_string()),
        source_turn_id: Some("turn-a".to_string()),
        trigger_message_id: "trigger-a".to_string(),
        initial_message: "continue".to_string(),
        fallback_message: None,
        initial_event_json: Some("{}".to_string()),
        state: "initializing".to_string(),
        auto_follow: None,
        last_bot_active_at: None,
        last_observed_seq: 0,
    };
    store.claim_feishu_thread_binding(&binding, 1).unwrap();

    assert_eq!(
        store
            .claim_pending_feishu_thread_bindings("provider-a", "loop-a", 2)
            .unwrap()
            .len(),
        1
    );
    assert!(store
        .claim_pending_feishu_thread_bindings("provider-a", "loop-a", 3)
        .unwrap()
        .is_empty());
    assert!(store
        .claim_pending_feishu_thread_bindings("provider-b", "loop-a", 3)
        .unwrap()
        .is_empty());
    assert!(store
        .claim_pending_feishu_thread_bindings("provider-a", "loop-b", 4)
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .release_feishu_thread_recovery_claims("provider-a", "loop-b", 5)
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .release_feishu_thread_recovery_claims("provider-a", "loop-a", 6)
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .claim_pending_feishu_thread_bindings("provider-a", "loop-c", 7)
            .unwrap()
            .len(),
        1
    );

    rusqlite::Connection::open(store.file_path())
        .unwrap()
        .execute(
            "UPDATE im_feishu_thread_bindings
             SET state = 'recovering', recovery_token = 'foreign-process:loop-z:claim'",
            [],
        )
        .unwrap();
    assert_eq!(
        store
            .claim_pending_feishu_thread_bindings("provider-a", "loop-d", 8)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn topic_sessions_persist_runner_work_dir_and_resolve_group_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let mut event = group_event("message-a", "chat-a", "sender-a", "hello", Vec::new(), 1);
    event.provider_id = "provider-a".to_string();
    store.record_event(&event, "event").unwrap();
    let group_session = build_group_session_key("provider-a", "chat-a");
    store
        .set_work_dir_by_session(&group_session, "/tmp/group-work")
        .unwrap();
    store
        .set_runner_id_by_session(&group_session, "codex-group")
        .unwrap();

    let topic_session = build_group_thread_session_key("provider-a", "chat-a", "topic-a");
    let binding = FeishuThreadBinding {
        provider_id: "provider-a".to_string(),
        chat_id: "chat-a".to_string(),
        feishu_thread_id: "topic-a".to_string(),
        root_message_id: "root-a".to_string(),
        derived_session_key: topic_session.clone(),
        source_kind: "local_checkpoint".to_string(),
        source_message_id: "root-a".to_string(),
        source_adapter: Some("codex".to_string()),
        source_thread_id: Some("thread-a".to_string()),
        source_turn_id: Some("turn-a".to_string()),
        trigger_message_id: "trigger-a".to_string(),
        initial_message: "continue".to_string(),
        fallback_message: None,
        initial_event_json: None,
        state: "initializing".to_string(),
        auto_follow: None,
        last_bot_active_at: None,
        last_observed_seq: 0,
    };
    store.claim_feishu_thread_binding(&binding, 2).unwrap();
    store
        .initialize_feishu_thread_session_settings(
            "provider-a",
            "chat-a",
            &topic_session,
            Some("codex-source"),
            3,
        )
        .unwrap();
    assert_eq!(
        store.work_dir_by_session(&topic_session).unwrap(),
        Some(std::path::PathBuf::from("/tmp/group-work"))
    );
    assert_eq!(
        store
            .runner_id_by_session(&topic_session)
            .unwrap()
            .as_deref(),
        Some("codex-source")
    );
    assert_eq!(
        store
            .binding_by_session(&topic_session)
            .unwrap()
            .unwrap()
            .chat_id,
        "chat-a"
    );

    store
        .set_work_dir_by_session(&topic_session, "/tmp/topic-work")
        .unwrap();
    store
        .set_runner_id_by_session(&topic_session, "traex-topic")
        .unwrap();
    store
        .initialize_feishu_thread_session_settings(
            "provider-a",
            "chat-a",
            &topic_session,
            Some("codex-source-newer"),
            4,
        )
        .unwrap();
    assert_eq!(
        store.work_dir_by_session(&topic_session).unwrap(),
        Some(std::path::PathBuf::from("/tmp/topic-work"))
    );
    assert_eq!(
        store
            .runner_id_by_session(&topic_session)
            .unwrap()
            .as_deref(),
        Some("traex-topic")
    );
    assert_eq!(
        store
            .runner_id_by_session(&group_session)
            .unwrap()
            .as_deref(),
        Some("codex-group")
    );
}

#[test]
fn topic_binding_state_update_clears_recovery_claim_and_persists_terminal_state() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let binding = FeishuThreadBinding {
        provider_id: "provider-a".to_string(),
        chat_id: "chat-a".to_string(),
        feishu_thread_id: "topic-a".to_string(),
        root_message_id: "root-a".to_string(),
        derived_session_key: "derived-a".to_string(),
        source_kind: "local_checkpoint".to_string(),
        source_message_id: "root-a".to_string(),
        source_adapter: Some("codex".to_string()),
        source_thread_id: Some("thread-a".to_string()),
        source_turn_id: Some("turn-a".to_string()),
        trigger_message_id: "trigger-a".to_string(),
        initial_message: "continue".to_string(),
        fallback_message: None,
        initial_event_json: None,
        state: "initializing".to_string(),
        auto_follow: None,
        last_bot_active_at: None,
        last_observed_seq: 0,
    };
    store.claim_feishu_thread_binding(&binding, 1).unwrap();
    assert_eq!(
        store
            .claim_pending_feishu_thread_bindings("provider-a", "loop-a", 2)
            .unwrap()
            .len(),
        1
    );

    store
        .update_feishu_thread_binding_state("provider-a", "chat-a", "topic-a", "ready", 3)
        .unwrap();
    assert_eq!(
        store
            .feishu_thread_binding("provider-a", "chat-a", "topic-a")
            .unwrap()
            .unwrap()
            .state,
        "ready"
    );
    let recovery_token: Option<String> = rusqlite::Connection::open(store.file_path())
        .unwrap()
        .query_row(
            "SELECT recovery_token FROM im_feishu_thread_bindings WHERE provider_id = 'provider-a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(recovery_token.is_none());
}

#[test]
fn only_supported_healthy_anchors_are_derivable() {
    let base = FeishuMessageAnchor {
        provider_id: "provider".to_string(),
        chat_id: "chat".to_string(),
        message_id: "card".to_string(),
        source_session_key: "session".to_string(),
        run_id: None,
        runner_id: "runner".to_string(),
        adapter: "codex".to_string(),
        transport: "app_server".to_string(),
        external_thread_id: Some("thread".to_string()),
        external_turn_id: Some("turn".to_string()),
        checkpoint_thread_id: None,
        status: "ready".to_string(),
    };
    assert!(base.is_derivable());
    assert!(!FeishuMessageAnchor {
        adapter: "mock".to_string(),
        ..base.clone()
    }
    .is_derivable());
    assert!(!FeishuMessageAnchor {
        transport: "exec".to_string(),
        ..base.clone()
    }
    .is_derivable());
    assert!(!FeishuMessageAnchor {
        external_thread_id: None,
        ..base.clone()
    }
    .is_derivable());
    assert!(!FeishuMessageAnchor {
        status: "failed".to_string(),
        ..base.clone()
    }
    .is_derivable());
    assert!(FeishuMessageAnchor {
        adapter: "traex".to_string(),
        external_thread_id: None,
        external_turn_id: None,
        status: "pending".to_string(),
        ..base.clone()
    }
    .is_derivable());
    assert!(!FeishuMessageAnchor {
        adapter: "traex".to_string(),
        external_thread_id: Some("mutable-source".to_string()),
        checkpoint_thread_id: None,
        status: "ready".to_string(),
        ..base.clone()
    }
    .is_derivable());
    assert!(FeishuMessageAnchor {
        adapter: "traex".to_string(),
        checkpoint_thread_id: Some("immutable-checkpoint".to_string()),
        status: "ready".to_string(),
        ..base
    }
    .is_derivable());
}

#[test]
fn main_group_turn_excludes_topic_messages() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let mut topic = group_event("topic", "chat-a", "u1", "topic background", Vec::new(), 1);
    topic.message.as_mut().unwrap().thread_id = Some("thread-a".to_string());
    topic.message.as_mut().unwrap().root_id = Some("root-a".to_string());
    let trigger = group_event("trigger", "chat-a", "u2", "run", Vec::new(), 2);
    store.record_event(&topic, "event").unwrap();
    store.record_event(&trigger, "event").unwrap();
    let turn = store
        .prepare_turn(&trigger, GroupTriggerKind::Mention, "run")
        .unwrap();
    assert_eq!(turn.message_count, 1);
    assert!(!turn.prompt.contains("topic background"));
}

#[test]
fn bare_mention_in_thread_or_root_triggers_agent_and_bare_mention_helper_distinguishes_help() {
    let bot = FeishuBotIdentity {
        open_id: "ou_bot".to_string(),
        name: Some("Bifrost".to_string()),
    };
    let mut thread_bare = group_event("t1", "c1", "u1", "@_user_1", vec![bot_mention()], 1);
    thread_bare.message.as_mut().unwrap().thread_id = Some("omt_1".to_string());
    assert_eq!(
        classify_group_message(thread_bare.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: String::new(),
            command_prefix: None,
        }
    );
    assert!(is_bare_bot_mention(
        thread_bare.message.as_ref().unwrap(),
        Some(&bot)
    ));

    let mut root_bare = group_event("t2", "c1", "u1", "@_user_1", vec![bot_mention()], 2);
    root_bare.message.as_mut().unwrap().root_id = Some("om_root".to_string());
    assert_eq!(
        classify_group_message(root_bare.message.as_ref().unwrap(), Some(&bot), false),
        GroupMessageDisposition::AgentTrigger {
            kind: GroupTriggerKind::Mention,
            active_request: String::new(),
            command_prefix: None,
        }
    );

    let explicit_help = group_event("t3", "c1", "u1", "@_user_1 /help", vec![bot_mention()], 3);
    assert!(!is_bare_bot_mention(
        explicit_help.message.as_ref().unwrap(),
        Some(&bot)
    ));
}

#[test]
fn thread_prompt_builders_cover_bare_mention_full_history_and_budget_truncation() {
    let bare_root_only = build_feishu_thread_prompt(
        "ou_root",
        Some("Alice"),
        "根问题",
        "ou_u",
        Some("Bob"),
        "  ",
    );
    assert!(bare_root_only.contains("根问题"));
    assert!(bare_root_only.contains(FEISHU_THREAD_BARE_MENTION_INSTRUCTION));

    let empty_bare = build_feishu_thread_history_prompt(&[], false, "ou_u", Some("Bob"), "");
    assert!(empty_bare.contains(FEISHU_THREAD_BARE_MENTION_NO_CONTEXT_INSTRUCTION));
    let empty_explicit =
        build_feishu_thread_history_prompt(&[], false, "ou_u", Some("Bob"), "请看下");
    assert!(empty_explicit.contains("请看下"));

    let entries = vec![
        FeishuThreadHistoryEntry {
            message_id: "m1".to_string(),
            sender_id: "ou_alice".to_string(),
            sender_name: Some("Alice".to_string()),
            sender_type: Some("user".to_string()),
            text: "线上接口 500 了".to_string(),
            mentions: Vec::new(),
            image_count: 1,
            file_names: vec!["stack.log".to_string()],
            extra_attachment_count: 0,
        },
        FeishuThreadHistoryEntry {
            message_id: "m2".to_string(),
            sender_id: "cli_bot".to_string(),
            sender_name: None,
            sender_type: Some("app".to_string()),
            text: "初步定位是超时".to_string(),
            mentions: Vec::new(),
            image_count: 2,
            file_names: Vec::new(),
            extra_attachment_count: 0,
        },
        FeishuThreadHistoryEntry {
            message_id: "m3".to_string(),
            sender_id: "ou_bob".to_string(),
            sender_name: None,
            sender_type: Some("user".to_string()),
            text: String::new(),
            mentions: Vec::new(),
            image_count: 0,
            file_names: Vec::new(),
            extra_attachment_count: 2,
        },
        FeishuThreadHistoryEntry {
            message_id: "m4".to_string(),
            sender_id: "ou_carol".to_string(),
            sender_name: None,
            sender_type: Some("user".to_string()),
            text: String::new(),
            mentions: Vec::new(),
            image_count: 0,
            file_names: Vec::new(),
            extra_attachment_count: 0,
        },
    ];
    let full = build_feishu_thread_history_prompt(&entries, false, "ou_u", Some("Dave"), "");
    assert!(full.contains("完整消息记录（按时间顺序，共 4 条）"));
    assert!(full.contains("线上接口 500 了 [图片] [文件 stack.log]"));
    assert!(full.contains("(bot)：初步定位是超时 [图片 2 张]"));
    assert!(full.contains("[附件 2 个]"));
    assert!(full.contains("[无文本内容]"));
    assert!(full.contains(FEISHU_THREAD_BARE_MENTION_INSTRUCTION));

    let single_explicit = build_feishu_thread_history_prompt(
        &entries[..1],
        false,
        "ou_u",
        Some("Dave"),
        "帮我修一下",
    );
    assert!(single_explicit.contains("话题根消息（仅作为上下文）"));
    assert!(single_explicit.contains("帮我修一下"));

    // Budget truncation keeps root + omission marker + most recent entries
    let big_entries: Vec<FeishuThreadHistoryEntry> = (0..10)
        .map(|i| FeishuThreadHistoryEntry {
            message_id: format!("big_{i}"),
            sender_id: format!("ou_{i}"),
            sender_name: None,
            sender_type: Some("user".to_string()),
            text: format!("msg-{i}-{}", "x".repeat(120)),
            mentions: Vec::new(),
            image_count: 0,
            file_names: Vec::new(),
            extra_attachment_count: 0,
        })
        .collect();
    let truncated = build_feishu_thread_history_prompt_with_budget(
        &big_entries,
        false,
        "ou_u",
        None,
        "总结",
        400,
    );
    assert!(truncated.contains("msg-0-"));
    assert!(truncated.contains("话题中间部分历史消息因长度上限已省略"));
    assert!(truncated.contains("msg-9-"));
    assert!(truncated.contains("总结"));

    let single_huge_entry = FeishuThreadHistoryEntry {
        message_id: "huge_0".to_string(),
        sender_id: "ou_0".to_string(),
        sender_name: None,
        sender_type: Some("user".to_string()),
        text: "超".repeat(400),
        mentions: Vec::new(),
        image_count: 0,
        file_names: Vec::new(),
        extra_attachment_count: 0,
    };
    let single_huge = build_feishu_thread_history_prompt_with_budget(
        std::slice::from_ref(&single_huge_entry),
        false,
        "ou_u",
        None,
        "",
        256,
    );
    assert!(single_huge.contains("部分更早/中间消息因上限已截取"));
    assert!(single_huge.contains(FEISHU_THREAD_BARE_MENTION_INSTRUCTION));

    let pair_huge = build_feishu_thread_history_prompt_with_budget(
        &[
            single_huge_entry,
            FeishuThreadHistoryEntry {
                message_id: "huge_1".to_string(),
                sender_id: "ou_1".to_string(),
                sender_name: None,
                sender_type: Some("user".to_string()),
                text: format!("TAIL-{}", "尾".repeat(400)),
                mentions: Vec::new(),
                image_count: 0,
                file_names: Vec::new(),
                extra_attachment_count: 0,
            },
        ],
        false,
        "ou_u",
        None,
        "",
        300,
    );
    assert!(pair_huge.contains("话题中间部分历史消息因长度上限已省略"));
    assert!(pair_huge.contains("TAIL-"));
}

#[test]
fn store_thread_queries_and_bare_group_prompt_handle_ambient_and_empty_context() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());

    assert!(!store
        .has_unassigned_ambient_messages("feishu-main", "oc_chat")
        .unwrap());
    // System command alone does not count as ambient conversation
    let status_cmd = group_event("cmd1", "oc_chat", "u1", "/status", Vec::new(), 1);
    store.record_event(&status_cmd, "event").unwrap();
    assert!(!store
        .has_unassigned_ambient_messages("feishu-main", "oc_chat")
        .unwrap());

    // Thread messages are queryable in chronological order and do not affect main group ambient check
    let mut root = group_event("om_root", "oc_chat", "u1", "话题根", Vec::new(), 10);
    root.message.as_mut().unwrap().create_time = Some(100);
    store.record_event(&root, "event").unwrap();
    let mut t1 = group_event("om_t1", "oc_chat", "u2", "回复1", Vec::new(), 11);
    t1.message.as_mut().unwrap().thread_id = Some("omt_a".to_string());
    t1.message.as_mut().unwrap().root_id = Some("om_root".to_string());
    t1.message.as_mut().unwrap().create_time = Some(200);
    let mut t2 = group_event("om_t2", "oc_chat", "u3", "回复2", Vec::new(), 12);
    t2.message.as_mut().unwrap().thread_id = Some("omt_a".to_string());
    t2.message.as_mut().unwrap().root_id = Some("om_root".to_string());
    t2.message.as_mut().unwrap().create_time = Some(300);
    store.record_event(&t2, "event").unwrap();
    store.record_event(&t1, "event").unwrap();

    let fetched_root = store
        .message_by_id("feishu-main", "oc_chat", "om_root")
        .unwrap()
        .expect("root message exists");
    assert_eq!(fetched_root.text, "话题根");
    let thread_msgs = store
        .thread_messages("feishu-main", "oc_chat", "omt_a", 10)
        .unwrap();
    assert_eq!(
        thread_msgs
            .iter()
            .map(|m| m.message_id.as_str())
            .collect::<Vec<_>>(),
        vec!["om_t1", "om_t2"]
    );

    // Real ambient message in group activates unassigned ambient detection
    assert!(store
        .has_unassigned_ambient_messages("feishu-main", "oc_chat")
        .unwrap());
    let bare_trigger = group_event(
        "m_bare",
        "oc_chat",
        "u4",
        "@_user_1",
        vec![bot_mention()],
        20,
    );
    store.record_event(&bare_trigger, "event").unwrap();
    let turn_with_bg = store
        .prepare_turn(&bare_trigger, GroupTriggerKind::Mention, "")
        .unwrap();
    assert!(turn_with_bg.prompt.contains("话题根"));
    assert!(turn_with_bg
        .prompt
        .contains(FEISHU_GROUP_BARE_MENTION_INSTRUCTION));
    assert!(!store
        .has_unassigned_ambient_messages("feishu-main", "oc_chat")
        .unwrap());

    // Bare trigger with zero background still produces non-empty greeting instruction
    let bare_zero = group_event(
        "m_bare_zero",
        "oc_chat",
        "u4",
        "@_user_1",
        vec![bot_mention()],
        21,
    );
    store.record_event(&bare_zero, "event").unwrap();
    let turn_zero = store
        .prepare_turn(&bare_zero, GroupTriggerKind::Mention, "")
        .unwrap();
    assert!(turn_zero
        .prompt
        .contains(FEISHU_GROUP_BARE_MENTION_NO_CONTEXT_INSTRUCTION));
}

#[test]
fn non_owner_dm_group_store_persists_lookup_burst_window_and_isolation_flag() {
    let dir = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(dir.path());

    assert!(!store.is_non_owner_dm_group("feishu-main", "oc_auto_1"));
    assert!(!store.is_non_owner_dm_group("", "oc_auto_1"));
    assert!(!store.is_non_owner_dm_group("feishu-main", ""));
    assert_eq!(
        store
            .non_owner_dm_group_by_source_message("feishu-main", "")
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .recent_non_owner_dm_group("feishu-main", "", 0)
            .unwrap(),
        None
    );

    let record = NonOwnerDmGroupRecord {
        provider_id: "feishu-main".to_string(),
        chat_id: "oc_auto_1".to_string(),
        requester_open_id: "ou_alice".to_string(),
        owner_open_id: "ou_owner".to_string(),
        source_message_id: "om_dm_1".to_string(),
        group_name: "协作任务 · Alice".to_string(),
        created_at: 1_000,
        updated_at: 1_000,
    };
    store.save_non_owner_dm_group(&record).unwrap();

    assert!(store.is_non_owner_dm_group("feishu-main", "oc_auto_1"));
    assert!(!store.is_non_owner_dm_group("other-provider", "oc_auto_1"));

    let by_msg = store
        .non_owner_dm_group_by_source_message("feishu-main", "om_dm_1")
        .unwrap()
        .expect("lookup by source_message_id");
    assert_eq!(by_msg.chat_id, "oc_auto_1");
    assert_eq!(by_msg.requester_open_id, "ou_alice");

    assert!(store
        .recent_non_owner_dm_group("feishu-main", "ou_alice", 900)
        .unwrap()
        .is_some());
    assert!(store
        .recent_non_owner_dm_group("feishu-main", "ou_alice", 1_500)
        .unwrap()
        .is_none());

    store
        .touch_non_owner_dm_group("feishu-main", "oc_auto_1", 2_000)
        .unwrap();
    let touched = store
        .recent_non_owner_dm_group("feishu-main", "ou_alice", 1_500)
        .unwrap()
        .expect("touched record within window");
    assert_eq!(touched.updated_at, 2_000);
}
