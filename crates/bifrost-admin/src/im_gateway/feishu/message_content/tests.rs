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
