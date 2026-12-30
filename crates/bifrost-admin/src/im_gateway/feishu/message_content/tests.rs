use super::*;
use serde_json::json;

#[test]
fn receive_matrix_preserves_readable_fields_in_both_paths() {
    for (kind, body, expected) in [
        ("text", json!({"text":"hello"}), "hello"),
        (
            "post",
            json!({"en_us":{"content":[[{"tag":"text","text":"hello"}]]}}),
            "hello",
        ),
        (
            "system",
            json!({"template":"{from_user} 邀请 {to_chatters}","from_user":["A"],"to_chatters":["B","C"]}),
            "A 邀请 B, C",
        ),
        (
            "system",
            json!({"template":"{divider_text}","divider_text":{"text":"新话题"}}),
            "新话题",
        ),
        ("share_chat", json!({"chat_id":"oc_id"}), "oc_id"),
        ("share_user", json!({"user_id":"ou_id"}), "ou_id"),
        ("sticker", json!({"file_key":"file_s"}), "表情包"),
        (
            "folder",
            json!({"file_name":"资料","file_key":"folder_key"}),
            "资料",
        ),
        (
            "location",
            json!({"name":"河畔","latitude":1.2,"longitude":"3.4"}),
            "河畔 (1.2, 3.4)",
        ),
        (
            "vote",
            json!({"topic":"选择","options":["甲",{"text":"乙"}]}),
            "选择 | 选项: 甲 / 乙",
        ),
        (
            "todo",
            json!({"task_id":"task","due_time":"123","summary":{"content":[[{"tag":"text","text":"整理"}]]}}),
            "整理 task_id=task 截止 1970-01-01",
        ),
        ("red_packet", json!({"text":"红包"}), "红包"),
        (
            "video_chat",
            json!({"topic":"meeting","start_time":1}),
            "meeting 开始: 1970-01-01",
        ),
        (
            "calendar",
            json!({"summary":"安排","start_time":1,"end_time":"2"}),
            "安排 开始: 1970-01-01 00:00:00 UTC 结束: 1970-01-01 00:00:00 UTC",
        ),
        ("general_calendar", json!({"summary":"转移"}), "转移"),
        ("share_calendar_event", json!({"summary":"分享"}), "分享"),
        (
            "interactive",
            json!({"elements":[[{"tag":"text","text":"内容"}]]}),
            "内容",
        ),
        (
            "card",
            json!({"body":{"elements":[{"tag":"markdown","content":"结论"}]}}),
            "结论",
        ),
        (
            "merge_forward",
            json!({"content":"合并转发的消息"}),
            "合并转发",
        ),
        (
            "new_type",
            json!({"title":"预览","data":{"text":"secret"},"file_key":"file_x"}),
            "[new_type] 预览",
        ),
        ("future", json!({"value":"secret"}), "[future]"),
        ("future", json!("更新内容"), "[future] 更新内容"),
        (
            "system",
            json!({"template":"{token}","token":"secret"}),
            "{token}",
        ),
        (
            "interactive",
            json!({"body":{"elements":[{"tag":"table","columns":[{"name":"item","display_name":"名称"},{"name":"qty"}],"rows":[{"item":"水","qty":2,"internal":"secret"}]}]}}),
            "名称=水 | qty=2",
        ),
        ("file", json!({"file_name":"缺失资源"}), "缺失资源"),
    ] {
        let raw = json!({
            "header":{"event_id":"evt","event_type":"im.message.receive_v1"},
            "event":{"message":{"message_type":kind,"content":body.to_string()},
                "sender":{"sender_id":{"open_id":"ou_x"}}}
        });
        let event = normalize_feishu_event(&raw, "p").unwrap().message.unwrap();
        let fetched = message_read::parse_items(
            "om",
            &[json!({
                "message_id":"om","msg_type":kind,"body":{"content":body.to_string()}
            })],
        )
        .unwrap();
        if kind == "merge_forward" {
            assert!(fetched.text.contains("暂无可读取的子消息"));
        } else {
            assert_eq!(event.text, fetched.text);
        }
        assert!(event.text.contains(expected), "{kind}: {}", event.text);
        assert!(!event.text.contains("secret") && event.files.is_empty());
    }
    assert_eq!(decode_content(&json!("plain text")), json!("plain text"));
    assert_eq!(
        parse_message("text", &json!("plain text"), &[]).text,
        "plain text"
    );
}

#[test]
fn rich_text_preserves_rows_at_links_and_unique_media() {
    let mentions = vec![ImMention {
        key: "@_user_1".into(),
        open_id: Some("ou_bot".into()),
        ..Default::default()
    }];
    let post = json!({"zh_cn":{"title":"主题","content":[[{"tag":"text","text":"旧版"},{"tag":"img","image_key":"img_1"},{"tag":"media","file_key":"file_v"}]],
        "content_v2":[[{"tag":"md","text":"<at user_id=\"ou_bot\"></at> ![img](img_1) ![img](img_2)"}],
        [{"tag":"a","href":"https://example.org","text":"链接"},{"tag":"a","href":"url"},{"tag":"emotion","emoji_type":"SMILE"}],
        [{"tag":"hr"}],[{"tag":"code_block","language":"GO","text":"func main() {}"}],
        [{"tag":"media","file_key":"file_v","image_key":"img_cover","duration":"1300","file_name":"demo.mp4","size":"42"}]]}});
    let p = parse_message("post", &post, &mentions);
    assert!(p.text.starts_with("主题\n@_user_1"));
    assert!(p
        .text
        .contains("[链接](https://example.org)url[表情:SMILE]"));
    assert!(
        p.text.contains("---")
            && p.text.contains("```go\nfunc main() {}")
            && !p.text.contains("旧版")
    );
    assert_eq!(
        p.images
            .iter()
            .map(|i| i.file_key.as_str())
            .collect::<Vec<_>>(),
        ["img_1", "img_2", "img_cover"]
    );
    assert_eq!(p.files.len(), 1);
    assert_eq!(p.files[0].media_kind, ImFileMediaKind::Video);
    assert_eq!(p.files[0].size_bytes, Some(42));
    assert_eq!(p.files[0].duration_ms, Some(1300));
    for kind in ["media", "video", "audio"] {
        let p = parse_message(kind, &json!({"file_key":"file_1","duration":777}), &[]);
        assert!(p.text.contains("777"));
        assert_eq!(
            p.files[0].media_kind,
            if kind == "audio" {
                ImFileMediaKind::Voice
            } else {
                ImFileMediaKind::Video
            }
        );
    }
    assert!(
        parse_message("file", &json!({"file_key":"../invalid"}), &[])
            .files
            .is_empty()
    );
}

#[test]
fn resources_match_receive_and_get_for_all_downloadable_kinds() {
    for (kind, body, counts) in [
        ("image", json!({"image_key":"img_png"}), (1, 0)),
        ("file", json!({"file_key":"file_x"}), (0, 1)),
        (
            "audio",
            json!({"file_key":"file_sound","duration":300}),
            (0, 1),
        ),
        (
            "media",
            json!({"file_key":"file_video","image_key":"img_poster"}),
            (1, 1),
        ),
        (
            "video",
            json!({"file_key":"file_video","image_key":"img_poster"}),
            (1, 1),
        ),
        (
            "post",
            json!({"content":[[{"tag":"img","image_key":"img_photo"},{"tag":"media","file_key":"file_clip"}]]}),
            (1, 1),
        ),
    ] {
        let raw = json!({"header":{"event_id":"evt","event_type":"im.message.receive_v1"},
            "event":{"message":{"message_type":kind,"content":body},"sender":{"sender_id":{"open_id":"ou_x"}}}});
        let a = normalize_feishu_event(&raw, "p").unwrap().message.unwrap();
        let b = message_read::parse_items(
            "id",
            &[json!({"message_id":"id","msg_type":kind,"body":{"content":body.to_string()}})],
        )
        .unwrap();
        assert_eq!(a.text, b.text);
        assert_eq!((a.images.len(), a.files.len()), counts);
        assert_eq!(json!([a.images, a.files]), json!([b.images, b.files]));
    }
}

#[test]
fn test_feishu_message_parser_edge_cases_and_fallbacks() {
    assert_eq!(decode_content(&Value::Null), json!({}));
    assert_eq!(decode_content(&json!("  ")), json!({}));
    assert_eq!(
        decode_content(&json!("Merged and Forwarded Message")),
        json!("Merged and Forwarded Message")
    );
    for body in [json!("plain"), json!({}), json!({"template":"  "})] {
        assert_eq!(system_message(&body), "[系统消息]");
    }
    assert_eq!(
        system_message(
            &json!({"template":"{from_user}-{to_chatters}-{divider_text}-{missing}","from_user":3,"to_chatters":true,"divider_text":{"i18n_text":{"ja_jp":"新しいスレッド"}}})
        ),
        "[系统消息] 3-true-新しいスレッド-{missing}"
    );
    for (kind, body, expected) in [
        ("calendar", json!({}), "[日程邀请]"),
        (
            "calendar",
            json!({"start_time":1710000000000u64}),
            "[日程邀请] 开始: 2024-03-09 16:00:00 UTC",
        ),
        (
            "calendar",
            json!({"end_time":1710000000000u64}),
            "[日程邀请] 结束: 2024-03-09 16:00:00 UTC",
        ),
        ("hongbao", json!({"text":"恭喜发财"}), "[红包] 恭喜发财"),
        ("todo", json!({"summary":"写单测"}), "[飞书任务] 写单测"),
        (
            "custom_str",
            json!("raw payload"),
            "[custom_str] raw payload",
        ),
        ("custom_arr", json!([1, 2]), "[custom_arr]"),
        (
            "custom_text",
            json!({"text":"fallback text"}),
            "[custom_text] fallback text",
        ),
    ] {
        assert_eq!(parse_message(kind, &body, &[]).text, expected);
    }
    // Duration formatting sub-second / whole seconds / fractional seconds
    assert_eq!(format_feishu_duration_ms(500), "500ms");
    assert_eq!(format_feishu_duration_ms(3000), "3s");
    assert_eq!(format_feishu_duration_ms(1250), "1.2s");
    assert_eq!(format_feishu_timestamp_ms(u64::MAX), u64::MAX.to_string());

    // Empty variants for each typed message produce stable placeholders
    for (msg_type, expected) in [
        ("interactive", "[interactive]"),
        ("audio", "[语音消息]"),
        ("media", "[视频消息]"),
        ("sticker", "[表情包消息]"),
        ("folder", "[文件夹消息]"),
        ("share_chat", "[群名片]"),
        ("share_user", "[个人名片]"),
        ("location", "[位置消息]"),
        ("hongbao", "[红包]"),
        ("video_chat", "[视频通话]"),
        ("todo", "[飞书任务]"),
        ("vote", "[投票消息]"),
        ("custom_empty", "[custom_empty]"),
    ] {
        let parsed = parse_message(msg_type, &json!({}), &[]);
        assert_eq!(parsed.text, expected, "msg_type={msg_type}");
    }

    // Post edge cases: title-only, duplicate title prefix, unknown locale, content_v2-only, non-matrix array, href-only <a>
    assert_eq!(
        extract_feishu_message_text(&serde_json::json!({"title": "仅标题"}), &[]),
        "仅标题"
    );
    assert_eq!(
        extract_feishu_message_text(
            &serde_json::json!({"title": "重复", "content": [[{"tag": "text", "text": "重复正文"}]]}),
            &[]
        ),
        "重复\n重复正文"
    );
    assert_eq!(
        extract_feishu_message_text(
            &serde_json::json!({"fr_fr": {"content_v2": [[{"tag": "md", "text": "bonjour"}]]}}),
            &[]
        ),
        "bonjour"
    );
    assert_eq!(
        extract_feishu_message_text(
            &serde_json::json!({"content": [{"tag": "a", "href": "https://example.com"}]}),
            &[]
        ),
        "https://example.com"
    );

    // Snapshot merge_forward attachment extraction skips deleted items and deduplicates
    let snapshot = serde_json::json!({
        "_bifrost_merge_forward_items": [
            {"message_id": "m_del", "msg_type": "image", "deleted": true, "content": {"image_key": "img_del"}},
            {"message_id": "m_1", "msg_type": "image", "deleted": false, "content": {"image_key": "img_dup"}},
            {"message_id": "m_1", "msg_type": "image", "deleted": false, "content": {"image_key": "img_dup"}},
            {"message_id": "m_2", "msg_type": "file", "deleted": false, "content": {"file_key": "file_dup"}},
            {"message_id": "m_2", "msg_type": "file", "deleted": false, "content": {"file_key": "file_dup"}}
        ]
    });
    let (imgs, files) = parse_feishu_message_attachments("merge_forward", &snapshot);
    assert_eq!(imgs.len(), 1);
    assert_eq!(files.len(), 1);
}
#[test]
fn interactive_card_user_dsl_string_overrides_downgrade_placeholder_consistently() {
    let user_dsl = json!({
        "schema": "2.0",
        "header": {
            "title": {"tag": "plain_text", "content": "MR 审核超时提醒"},
            "subtitle": {"tag": "plain_text", "content": "Code Review Bot"},
            "text_tag_list": [
                {"tag": "text_tag", "text": {"tag": "plain_text", "content": "超时"}}
            ]
        },
        "body": {
            "elements": [
                {
                    "tag": "markdown",
                    "content": "<at id=ou_28209f6777a5cdcedd182ac73650ae7d mention_key=@_user_1></at> MR 审核请求已超过 3 小时，请尽快处理"
                }
            ]
        }
    });
    let card_payload = json!({
        "elements": [[
            {"image_key": "img_v3_0218s_3ee58619-76fa-4a23-97dc-2ddc1ad42f6g", "tag": "img"},
            {"tag": "text", "text": "请升级至最新版本客户端，以查看内容"},
            {"tag": "text", "text": ""}
        ]],
        "title": null,
        "user_dsl": user_dsl.to_string()
    });
    let inbound_raw = json!({
        "header": {"event_id": "evt_card2", "event_type": "im.message.receive_v1"},
        "event": {
            "message": {
                "message_id": "om_card2",
                "chat_id": "oc_group",
                "message_type": "interactive",
                "content": card_payload.to_string(),
                "mentions": [{
                    "key": "@_user_1",
                    "id": {"open_id": "ou_28209f6777a5cdcedd182ac73650ae7d"},
                    "name": "Alice"
                }]
            },
            "sender": {"sender_id": {"open_id": "ou_sender"}, "sender_type": "app"}
        }
    });
    let inbound = normalize_feishu_event(&inbound_raw, "p")
        .expect("normalize interactive card event")
        .message
        .expect("message payload");
    let fetched = message_read::parse_items(
        "om_card2",
        &[json!({
            "message_id": "om_card2",
            "chat_id": "oc_group",
            "msg_type": "interactive",
            "mentions": [{
                "key": "@_user_1",
                "id": "ou_28209f6777a5cdcedd182ac73650ae7d",
                "name": "Alice"
            }],
            "body": {"content": card_payload.to_string()}
        })],
    )
    .expect("parse fetched interactive card");

    assert_eq!(inbound.text, fetched.text);
    assert_eq!(
        inbound.text,
        "MR 审核超时提醒\nCode Review Bot\n超时\n@_user_1 MR 审核请求已超过 3 小时，请尽快处理"
    );
    assert!(!inbound.text.contains("请升级至最新版本客户端"));
    assert!(!inbound.text.contains("[卡片图片]"));
    assert!(inbound.images.is_empty());
    assert!(fetched.images.is_empty());
    let (att_images, att_files) = parse_feishu_message_attachments("interactive", &card_payload);
    assert!(att_images.is_empty());
    assert!(att_files.is_empty());

    // Without mentions list, `<at ...>` canonicalizes to `<at id=ou_...></at>` without dangling mention_key.
    let without_mentions = parse_message("interactive", &card_payload, &[]);
    assert!(without_mentions
        .text
        .contains("<at id=ou_28209f6777a5cdcedd182ac73650ae7d></at> MR 审核请求已超过 3 小时"));
    assert!(!without_mentions.text.contains("mention_key="));
}

#[test]
fn interactive_card_user_dsl_object_nested_components_and_business_images() {
    let mentions = vec![ImMention {
        key: "@_user_2".into(),
        open_id: Some("ou_alice".into()),
        name: Some("Alice".into()),
        ..Default::default()
    }];
    let card_payload = json!({
        "elements": [[
            {"image_key": "img_v3_downgrade_stub", "tag": "img"},
            {"tag": "text", "text": "请升级至最新版本客户端，以查看内容"}
        ]],
        "title": null,
        "user_dsl": {
            "schema": "2.0",
            "header": {
                "title": {"tag": "plain_text", "i18n": {"zh_cn": "发布报告", "en_us": "Release Report"}},
                "i18n_text_tag_list": {
                    "zh_cn": [{"tag": "text_tag", "text": {"tag": "plain_text", "content": "P1"}}]
                }
            },
            "body": {
                "elements": [
                    {"tag": "hr"},
                    {
                        "tag": "column_set",
                        "columns": [
                            {
                                "tag": "column",
                                "elements": [
                                    {"tag": "markdown", "content": "主图 ![chart](img_v3_md_chart)"},
                                    {"tag": "plain_text", "content": "环境：prod"}
                                ]
                            },
                            {
                                "tag": "column",
                                "elements": [
                                    {"tag": "at", "id": "ou_alice", "mention_key": "@_user_2"}
                                ]
                            }
                        ]
                    },
                    {"tag": "hr"},
                    {
                        "tag": "collapsible_panel",
                        "header": {"title": {"tag": "plain_text", "content": "展开详情"}},
                        "elements": [
                            {
                                "tag": "div",
                                "text": {"tag": "lark_md", "content": "**摘要** 正常"},
                                "fields": [
                                    {"is_short": true, "text": {"tag": "lark_md", "content": "附图 ![f](img_v3_field_md)"}}
                                ],
                                "extra": {"tag": "img", "img_key": "img_v3_div_extra"}
                            }
                        ]
                    },
                    {
                        "tag": "form",
                        "elements": [
                            {
                                "tag": "note",
                                "elements": [
                                    {"tag": "plain_text", "content": "备注信息"},
                                    {"tag": "img", "img_key": "img_v3_note", "alt": {"tag": "plain_text", "content": "备注图"}}
                                ]
                            },
                            {"tag": "action", "actions": [{"tag": "button", "text": {"tag": "plain_text", "content": "隐藏按钮"}}]},
                            {"tag": "button", "text": {"tag": "plain_text", "content": "提交"}, "url": "https://secret.example"}
                        ]
                    },
                    {
                        "tag": "img_combination",
                        "img_list": [
                            {"img_key": "img_v3_combo_1"},
                            {"img_key": "img_v3_combo_2", "alt": {"tag": "plain_text", "content": "组合图"}}
                        ]
                    },
                    {
                        "tag": "table",
                        "columns": [
                            {"name": "owner", "display_name": "负责人"},
                            {"name": "artifact", "display_name": "截图"},
                            {"name": "gallery", "display_name": "图集"}
                        ],
                        "rows": [
                            {
                                "owner": "<at id=ou_alice mention_key=@_user_2></at>",
                                "artifact": "![tbl](img_v3_tbl_md)",
                                "gallery": [{"img_key": "img_v3_tbl_obj", "content": "![nested](img_v3_tbl_nested)"}],
                                "hidden": "secret_cell"
                            }
                        ]
                    },
                    {"tag": "hr"}
                ]
            }
        }
    });

    let parsed = parse_message("interactive", &card_payload, &mentions);
    assert!(parsed.text.contains("发布报告"));
    assert!(parsed.text.contains("P1"));
    assert!(parsed.text.contains("主图 ![chart](img_v3_md_chart)"));
    assert!(parsed.text.contains("环境：prod"));
    assert!(parsed.text.contains("\n---\n"));
    assert!(!parsed.text.starts_with("---"));
    assert!(!parsed.text.ends_with("---"));
    assert!(parsed.text.contains("展开详情"));
    assert!(parsed.text.contains("**摘要** 正常"));
    assert!(parsed.text.contains("备注信息"));
    assert!(parsed.text.contains("备注图"));
    assert!(parsed.text.contains("组合图"));
    assert!(parsed.text.contains("负责人=@_user_2"));
    assert!(!parsed.text.contains("隐藏按钮"));
    assert!(!parsed.text.contains("提交"));
    assert!(!parsed.text.contains("secret.example"));
    assert!(!parsed.text.contains("secret_cell"));
    assert!(!parsed.text.contains("请升级至最新版本客户端"));

    let image_keys: Vec<&str> = parsed.images.iter().map(|i| i.file_key.as_str()).collect();
    assert_eq!(
        image_keys,
        vec![
            "img_v3_md_chart",
            "img_v3_field_md",
            "img_v3_div_extra",
            "img_v3_note",
            "img_v3_combo_1",
            "img_v3_combo_2",
            "img_v3_tbl_md",
            "img_v3_tbl_obj",
            "img_v3_tbl_nested",
        ]
    );
    assert!(!image_keys.contains(&"img_v3_downgrade_stub"));

    let (att_images, _) = parse_feishu_message_attachments("interactive", &card_payload);
    assert_eq!(
        att_images
            .iter()
            .map(|i| i.file_key.as_str())
            .collect::<Vec<_>>(),
        image_keys
    );
}

#[test]
fn interactive_card_malformed_empty_user_dsl_and_card_1_0_fallbacks() {
    for bad_dsl in [
        json!(null),
        json!(""),
        json!("   "),
        json!("{not-valid-json"),
        json!("[1, 2, 3]"),
        json!({}),
        json!({"body": {"elements": [{"tag": "button", "text": {"tag": "plain_text", "content": "点我"}}]}}),
    ] {
        let card = json!({
            "header": {"title": {"tag": "plain_text", "content": "兼容标题"}},
            "elements": [
                {"tag": "div", "text": {"tag": "lark_md", "content": "兼容正文 ![pic](img_v3_v1)"}}
            ],
            "user_dsl": bad_dsl
        });
        let parsed = parse_message("interactive", &card, &[]);
        assert_eq!(parsed.text, "兼容标题\n兼容正文 ![pic](img_v3_v1)");
        assert_eq!(parsed.images.len(), 1);
        assert_eq!(parsed.images[0].file_key, "img_v3_v1");
    }

    // Pure downgrade card without user_dsl falls back to readable downgrade text and skips stub image attachment.
    let pure_downgrade_zh = json!({
        "elements": [[
            {"image_key": "img_v3_stub", "tag": "img"},
            {"tag": "text", "text": "请升级至最新版本客户端，以查看内容"}
        ]],
        "title": null
    });
    assert!(is_downgrade_placeholder_card(&pure_downgrade_zh));
    let parsed_stub = parse_message("interactive", &pure_downgrade_zh, &[]);
    assert_eq!(
        parsed_stub.text,
        "[卡片图片]\n请升级至最新版本客户端，以查看内容"
    );
    assert!(parsed_stub.images.is_empty());

    let pure_downgrade_en = json!({
        "elements": [[
            {"tag": "text", "text": "Please upgrade to the latest version of Feishu to view"}
        ]]
    });
    assert!(is_downgrade_placeholder_card(&pure_downgrade_en));
    assert!(!is_downgrade_placeholder_card(&json!({})));
    assert!(!is_downgrade_placeholder_card(&json!({
        "elements": [[{"tag": "text", "text": "请升级至最新版本客户端"}, {"tag": "text", "text": "真实业务内容"}]]
    })));

    // Image-only user_dsl still takes precedence over downgrade placeholder.
    let image_only_dsl = json!({
        "elements": [[
            {"image_key": "img_v3_stub", "tag": "img"},
            {"tag": "text", "text": "请升级至最新版本客户端，以查看内容"}
        ]],
        "user_dsl": json!({
            "body": {"elements": [{"tag": "img", "img_key": "img_v3_only_biz"}]}
        }).to_string()
    });
    assert!(!is_downgrade_placeholder_card(&image_only_dsl));
    let parsed_img_only = parse_message("interactive", &image_only_dsl, &[]);
    assert_eq!(parsed_img_only.text, "[卡片图片]");
    assert_eq!(parsed_img_only.images.len(), 1);
    assert_eq!(parsed_img_only.images[0].file_key, "img_v3_only_biz");

    // Card 1.0 i18n_elements + localized markdown image extraction.
    let i18n_card = json!({
        "i18n_elements": {
            "zh_cn": [
                {"tag": "markdown", "i18n_content": {"zh_cn": "说明 ![i18n](img_v3_i18n)"}}
            ]
        }
    });
    let parsed_i18n = parse_message("card", &i18n_card, &[]);
    assert_eq!(parsed_i18n.text, "说明 ![i18n](img_v3_i18n)");
    assert_eq!(parsed_i18n.images.len(), 1);
    assert_eq!(parsed_i18n.images[0].file_key, "img_v3_i18n");
}

#[test]
fn markdown_mention_normalization_handles_attributes_duplicate_names_and_fallbacks() {
    let mentions = vec![
        ImMention {
            key: "@_user_1".into(),
            open_id: Some("ou_alice".into()),
            name: Some("Alice".into()),
            ..Default::default()
        },
        ImMention {
            key: "@_user_2".into(),
            open_id: None,
            name: Some("Bob".into()),
            ..Default::default()
        },
    ];
    // Duplicate display name with a different open_id must not steal Alice's mention key.
    assert_eq!(
        normalize_markdown_mentions(r#"<at id="ou_other">Alice</at>"#, &mentions),
        "<at id=ou_other>Alice</at>"
    );
    // Name-only or open_id-less mention matches by name.
    assert_eq!(
        normalize_markdown_mentions(
            r#"<at user_name="Alice"></at> <at id="ou_bob">Bob</at>"#,
            &mentions
        ),
        "@_user_1 @_user_2"
    );
    // mention_key match works with mentions and falls back cleanly without mentions.
    assert_eq!(
        normalize_markdown_mentions(r#"<at mention_key="@_user_1"></at>"#, &mentions),
        "@_user_1"
    );
    assert_eq!(
        normalize_markdown_mentions(r#"<at mention_key="@_user_9"></at>"#, &[]),
        "@_user_9"
    );
    // Unrecognized attributes without id/mention_key stay verbatim.
    assert_eq!(
        normalize_markdown_mentions(r#"<at email="a@b.com"></at>"#, &[]),
        r#"<at email="a@b.com"></at>"#
    );
    // Empty attribute value is ignored without panic.
    assert_eq!(
        normalize_markdown_mentions(r#"<at id="" user_id='ou_alice'></at>"#, &mentions),
        "@_user_1"
    );
}
