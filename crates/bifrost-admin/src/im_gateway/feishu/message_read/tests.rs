use super::*;
use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use std::sync::Arc;

async fn spawn_message_api(reply_body: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    spawn_message_variants(reply_body, reply_body).await
}

async fn spawn_message_variants(
    original: &'static str,
    visible: &'static str,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback Feishu message fixture");
    let address = listener.local_addr().expect("fixture address");
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| async move {
                    let body = if request
                        .uri()
                        .path()
                        .ends_with("/auth/v3/tenant_access_token/internal")
                    {
                        r#"{"code":0,"tenant_access_token":"token","expire":7200}"#
                    } else if request
                        .uri()
                        .query()
                        .unwrap_or_default()
                        .contains("card_msg_content_type")
                    {
                        original
                    } else {
                        visible
                    };
                    Ok::<_, hyper::Error>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("Content-Type", "application/json")
                            .body(Full::new(Bytes::from_static(body.as_bytes())))
                            .unwrap(),
                    )
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (format!("http://{address}/open-apis"), task)
}

fn config(base_url: String) -> ImProviderConfig {
    ImProviderConfig {
        id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        display_name: "Feishu".to_string(),
        enabled: true,
        base_url: Some(base_url),
        app_id: Some("cli_test".to_string()),
        secret_ref: Some("secret".to_string()),
        owner_open_id: None,
        owner_auth_enabled: true,
        non_owner_dm_policy: Default::default(),
        event_connection_enabled: true,
        event_types: Vec::new(),
        agent_config: None,
        group_thread_auto_follow: None,
        created_at: 0,
        updated_at: 0,
    }
}

#[tokio::test]
async fn fetch_message_reads_original_interactive_card_content() {
    let (base_url, task) = spawn_message_api(
        r#"{"code":0,"data":{"items":[{"message_id":"om_card","chat_id":"oc_group","msg_type":"interactive","sender":{"id":"ou_other_bot","sender_type":"app"},"body":{"content":"{\"schema\":\"2.0\",\"header\":{\"title\":{\"tag\":\"plain_text\",\"content\":\"分析结果\"}},\"body\":{\"elements\":[{\"tag\":\"markdown\",\"content\":\"测试全部通过\"}]}}"},"create_time":"1710000000000"}]}}"#,
    )
    .await;
    let message = FeishuProvider::new()
        .fetch_message(&config(base_url), "om_card")
        .await
        .expect("fetch referenced card");
    assert_eq!(message.chat_id, "oc_group");
    assert_eq!(message.sender_type.as_deref(), Some("app"));
    assert_eq!(message.text, "分析结果\n测试全部通过");
    task.abort();
}

#[tokio::test]
async fn fetch_message_restores_mentions_from_rest_string_ids() {
    let (base_url, task) = spawn_message_api(
        r#"{"code":0,"data":{"items":[{"message_id":"om_text","chat_id":"oc_group","msg_type":"text","sender":{"id":"ou_sender","sender_type":"user"},"mentions":[{"key":"@_user_1","id":"ou_alice","id_type":"open_id","name":"Alice"}],"body":{"content":"{\"text\":\"@_user_1 please review\"}"}}]}}"#,
    )
    .await;
    let message = FeishuProvider::new()
        .fetch_message(&config(base_url), "om_text")
        .await
        .expect("fetch referenced text mention");
    assert_eq!(message.text, "@_user_1 please review");
    assert_eq!(message.mentions.len(), 1);
    assert_eq!(message.mentions[0].open_id.as_deref(), Some("ou_alice"));
    assert_eq!(message.mentions[0].name.as_deref(), Some("Alice"));
    task.abort();
}

#[tokio::test]
async fn fetch_message_extracts_referenced_image_and_file_attachments() {
    let (image_base_url, image_task) = spawn_message_api(
        r#"{"code":0,"data":{"items":[{"message_id":"om_image","chat_id":"oc_group","msg_type":"image","sender":{"id":"ou_sender","sender_type":"user"},"body":{"content":"{\"image_key\":\"img_v3_quoted\"}"}}]}}"#,
    )
    .await;
    let image = FeishuProvider::new()
        .fetch_message(&config(image_base_url), "om_image")
        .await
        .expect("fetch referenced image");
    assert_eq!(image.images.len(), 1);
    assert_eq!(image.images[0].file_key, "img_v3_quoted");
    assert!(image.files.is_empty());
    image_task.abort();

    let (file_base_url, file_task) = spawn_message_api(
        r#"{"code":0,"data":{"items":[{"message_id":"om_file","chat_id":"oc_group","msg_type":"file","sender":{"id":"ou_sender","sender_type":"user"},"body":{"content":"{\"file_key\":\"file_v3_quoted\",\"file_name\":\"需求说明.md\",\"mime_type\":\"text/markdown\",\"file_size\":12}"}}]}}"#,
    )
    .await;
    let file = FeishuProvider::new()
        .fetch_message(&config(file_base_url), "om_file")
        .await
        .expect("fetch referenced file");
    assert!(file.images.is_empty());
    assert_eq!(file.files.len(), 1);
    assert_eq!(file.files[0].file_key, "file_v3_quoted");
    assert_eq!(file.files[0].name.as_deref(), Some("需求说明.md"));
    assert_eq!(file.files[0].mime_type.as_deref(), Some("text/markdown"));
    assert_eq!(file.files[0].size_bytes, Some(12));
    file_task.abort();
}

#[tokio::test]
async fn fetch_message_permission_error_explains_required_scopes_and_publish_step() {
    let (base_url, task) =
        spawn_message_api(r#"{"code":230027,"msg":"Lack of necessary permissions"}"#).await;
    let error = FeishuProvider::new()
        .fetch_message(&config(base_url), "om_denied")
        .await
        .expect_err("missing read scope must fail")
        .to_string();
    assert!(error.contains("im:message:readonly"));
    assert!(error.contains("im:message.group_msg"));
    assert!(error.contains("创建并发布新版本"));
    task.abort();
}

#[tokio::test]
async fn fetch_message_covers_validation_api_parse_and_not_found_errors() {
    let provider = FeishuProvider::new();
    let closed = config("http://127.0.0.1:9/open-apis".to_string());
    assert!(provider
        .fetch_message(&closed, "  ")
        .await
        .expect_err("blank message id")
        .to_string()
        .contains("message_id is empty"));

    for (body, expected) in [
        ("not-json", "response parse failed"),
        (r#"{"code":42,"msg":"remote failure"}"#, "code=42"),
        (r#"{"code":0,"data":{"items":[]}}"#, "not found"),
    ] {
        let body = Box::leak(body.to_string().into_boxed_str());
        let (base_url, task) = spawn_message_api(body).await;
        let error = provider
            .fetch_message(&config(base_url), "om_error")
            .await
            .expect_err("fixture must fail")
            .to_string();
        assert!(error.contains(expected), "unexpected error: {error}");
        task.abort();
    }

    let error = provider
        .fetch_message(&closed, "om_closed")
        .await
        .expect_err("closed loopback endpoint must fail")
        .to_string();
    assert!(
        error.contains("token request failed")
            || error.contains("referenced message request failed")
    );
}

#[test]
fn message_read_permission_detection_and_help_cover_text_and_missing_app() {
    assert!(is_message_read_permission_error(0, "permission denied"));
    assert!(is_message_read_permission_error(0, "缺少权限"));
    assert!(is_message_read_permission_error(0, "scope missing"));
    assert!(!is_message_read_permission_error(0, "not found"));
    let help = message_read_permission_help(None);
    assert!(!help.contains("App ID"));
    assert!(help.contains("im:message:readonly"));
}

#[tokio::test]
async fn fetch_message_retries_cardkit_id_with_visible_card_representation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let server_reads = Arc::clone(&reads);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let reads = Arc::clone(&server_reads);
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let reads = Arc::clone(&reads);
                    async move {
                        let body = if request
                            .uri()
                            .path()
                            .ends_with("/auth/v3/tenant_access_token/internal")
                        {
                            r#"{"code":0,"tenant_access_token":"token","expire":7200}"#
                        } else if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                            assert!(request
                                .uri()
                                .query()
                                .unwrap_or_default()
                                .contains("card_msg_content_type=user_card_content"));
                            r#"{"code":0,"data":{"items":[{"message_id":"om_cardkit","chat_id":"oc_group","msg_type":"interactive","body":{"content":"{\"card_id\":\"AAq9card\"}"}}]}}"#
                        } else {
                            assert!(!request
                                .uri()
                                .query()
                                .unwrap_or_default()
                                .contains("card_msg_content_type"));
                            r#"{"code":0,"data":{"items":[{"message_id":"om_cardkit","chat_id":"oc_group","msg_type":"interactive","body":{"content":"{\"schema\":\"2.0\",\"body\":{\"elements\":[{\"tag\":\"markdown\",\"content\":\"CardKit 最终结论\"}]}}"}}]}}"#
                        };
                        Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from_static(
                            body.as_bytes(),
                        ))))
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    let message = FeishuProvider::new()
        .fetch_message(&config(format!("http://{address}/open-apis")), "om_cardkit")
        .await
        .expect("fetch visible CardKit representation");
    assert_eq!(message.text, "CardKit 最终结论");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    task.abort();
}

#[test]
fn card_text_extraction_keeps_visible_content_and_skips_actions() {
    let card = serde_json::json!({
        "schema": "2.0",
        "header": {"title": {"tag": "plain_text", "content": "分析结果"}},
        "body": {"elements": [
            {"tag": "markdown", "content": "结论：选择方案 A"},
            {"tag": "button", "text": {"tag": "plain_text", "content": "确认"}, "url": "https://secret.example"},
            {"tag": "collapsible_panel", "header": {"title": {"tag": "plain_text", "content": "证据"}}, "elements": [
                {"tag": "markdown", "content": "测试全部通过"}
            ]}
        ]}
    });
    let text = extract_card_text(&card);
    assert_eq!(text, "分析结果\n结论：选择方案 A\n证据\n测试全部通过");
    assert!(!text.contains("secret.example"));
}

#[test]
fn message_read_permission_help_is_actionable() {
    assert!(is_message_read_permission_error(
        230027,
        "Lack of necessary permissions"
    ));
    let help = message_read_permission_help(Some("cli_test"));
    assert!(help.contains("cli_test"));
    assert!(help.contains("im:message:readonly"));
    assert!(help.contains("im:message.group_msg"));
    assert!(help.contains("创建并发布新版本"));
}

#[test]
fn feishu_forward_tree_uses_requested_root_and_keeps_media_for_recovery() {
    let root = json!({"msg_type":"merge_forward","message_id":"root","chat_id":"chat"});
    let nested =
        json!({"msg_type":"merge_forward","message_id":"nested","upper_message_id":"root"});
    let text = json!({"msg_type":"text","message_id":"first","upper_message_id":"nested","sender":{"id":"ou_a"},"body":{"content":{"text":"hello @_user_1"}},"mentions":[{"key":"@_user_1","id":"ou_b","name":"Bob"}]});
    let file = json!({"msg_type":"media","message_id":"video","upper_message_id":"nested","body":{"content":{"file_name":"demo.mp4","image_key":"img_cover","file_key":"file_video"}}});
    let removed = json!({"message_id":"gone","deleted":true,"msg_type":"text","body":{"content":{"text":"secret"}}});
    let other = json!({"message_id":"wrong","upper_message_id":"not_here","msg_type":"text","body":{"content":{"text":"secret"}}});
    let tail =
        json!({"message_id":"last","msg_type":"interactive","body":{"content":{"title":"end"}}});
    let m = parse_items(
        "root",
        &[
            text.clone(),
            root.clone(),
            nested,
            text,
            file,
            removed.clone(),
            other,
            json!({"message_id":"other_chat","chat_id":"elsewhere","msg_type":"text","body":{"content":{"text":"secret"}}}),
            tail,
        ],
    )
    .unwrap();
    assert_eq!(m.chat_id, "chat");
    assert_eq!(m.text.matches("hello").count(), 1);
    assert!(m.text.contains("ou_b") && m.text.contains("ou_a") && m.text.contains("撤回"));
    assert!(m.text.find("hello").unwrap() < m.text.find("demo.mp4").unwrap());
    assert!(m.text.ends_with("end") && !m.text.contains("secret"));
    assert!(!m.raw_content.to_string().contains("secret"));
    let (images, files) = parse_feishu_message_attachments(&m.msg_type, &m.raw_content);
    assert_eq!(files[0].file_key, "file_video");
    assert_eq!(images[0].file_key, "img_cover");
    assert!(parse_items("gone", &[removed])
        .unwrap()
        .text
        .contains("撤回"));
    assert!(parse_items("root", &[root])
        .unwrap()
        .text
        .contains("暂无可读取"));
}

#[test]
fn feishu_card_and_forward_limits() {
    let card = json!({"header":{"title":{"i18n_content":{"zh_cn":"标题","en_us":"Title"}}},"i18n_elements":{"zh_cn":[{"tag":"column_set","columns":[{"elements":[{"tag":"at","user_id":"@_user_1"},{"tag":"img","alt":"示意图"}]}]}]},"callback":{"text":"secret"}});
    assert_eq!(
        extract_card_text(&card),
        "标题\n@_user_1\n[卡片图片]\n示意图"
    );
    let mut items = vec![json!({"message_id":"0","msg_type":"merge_forward"})];
    for i in 1..=12 {
        items.push(json!({"message_id":i.to_string(),"upper_message_id":(i-1).to_string(),"msg_type":"merge_forward"}));
    }
    items.push(
        json!({"message_id":"a","msg_type":"text","body":{"content":{"text":"大".repeat(20000)}}}),
    );
    items.push(
        json!({"message_id":"b","msg_type":"text","body":{"content":{"text":"unreachable"}}}),
    );
    let m = parse_items("0", &items).unwrap();
    assert!(m.text.contains("嵌套转发未展开") && m.text.contains("已截断"));
    assert!(!m.text.contains("unreachable"));
}

#[tokio::test]
async fn feishu_nested_cardkit_uses_matching_visible_item_or_keeps_siblings() {
    let original = r#"{"code":0,"data":{"items":[
        {"message_id":"root","chat_id":"chat","msg_type":"merge_forward"},
        {"message_id":"card","upper_message_id":"root","msg_type":"interactive","body":{"content":{"type":"card","data":{"card_id":"secret"}}}},
        {"message_id":"plain","upper_message_id":"root","msg_type":"text","body":{"content":{"text":"keep me"}}}
    ]}}"#;
    let visible = r#"{"code":0,"data":{"items":[
        {"message_id":"card","upper_message_id":"other","msg_type":"interactive","body":{"content":{"title":"secret"}}},
        {"message_id":"card","upper_message_id":"root","msg_type":"interactive","body":{"content":{"title":"visible card"}}}
    ]}}"#;
    for (fallback, expected) in [
        (visible, "visible card"),
        (r#"{"code":230027}"#, "[interactive]"),
    ] {
        let (url, server) = spawn_message_variants(original, fallback).await;
        let result = FeishuProvider::new()
            .fetch_message(&config(url), "root")
            .await
            .unwrap();
        assert!(result.text.contains(expected) && result.text.contains("keep me"));
        assert!(!result.text.contains("secret"));
        server.abort();
    }
}

#[tokio::test]
async fn fetch_message_expands_merge_forward_children_and_nested_items() {
    let payload = serde_json::json!({
        "code": 0,
        "data": {
            "items": [
                {
                    "message_id": "om_root_mf",
                    "chat_id": "oc_group",
                    "msg_type": "merge_forward",
                    "sender": {"id": "ou_forwarder", "sender_type": "user"},
                    "body": {"content": "Merged and Forwarded Message"},
                    "create_time": "1710000099000"
                },
                {
                    "message_id": "om_child_2",
                    "upper_message_id": "om_root_mf",
                    "chat_id": "oc_group",
                    "msg_type": "interactive",
                    "sender": {"id": "cli_bot", "sender_type": "app"},
                    "body": {
                        "content": serde_json::json!({
                            "schema": "2.0",
                            "header": {"title": {"tag": "plain_text", "content": "构建报告"}},
                            "body": {"elements": [{"tag": "markdown", "content": "CI 全部通过"}]}
                        }).to_string()
                    },
                    "create_time": "1710000002000"
                },
                {
                    "message_id": "om_child_1",
                    "upper_message_id": "om_root_mf",
                    "chat_id": "oc_group",
                    "msg_type": "text",
                    "sender": {"id": "ou_alice", "sender_type": "user"},
                    "body": {"content": r#"{"text":"先看第一条消息"}"#},
                    "create_time": "1710000001000"
                },
                {
                    "message_id": "om_child_3",
                    "upper_message_id": "om_root_mf",
                    "chat_id": "oc_group",
                    "msg_type": "image",
                    "sender": {"id": "ou_bob", "sender_type": "user"},
                    "body": {"content": r#"{"image_key":"img_v3_child"}"#},
                    "create_time": "1710000003000"
                },
                {
                    "message_id": "om_child_4",
                    "upper_message_id": "om_root_mf",
                    "chat_id": "oc_group",
                    "msg_type": "file",
                    "sender": {"id": "ou_bob", "sender_type": "user"},
                    "body": {"content": r#"{"file_key":"file_v3_child","file_name":"trace.log","file_size":42}"#},
                    "create_time": "1710000004000"
                },
                {
                    "message_id": "om_nested_mf",
                    "upper_message_id": "om_root_mf",
                    "chat_id": "oc_group",
                    "msg_type": "merge_forward",
                    "sender": {"id": "ou_carol", "sender_type": "user"},
                    "body": {"content": r#"{"content":"Merged and Forwarded Message"}"#},
                    "create_time": "1710000005000"
                },
                {
                    "message_id": "om_nested_leaf",
                    "upper_message_id": "om_nested_mf",
                    "chat_id": "oc_group",
                    "msg_type": "post",
                    "sender": {"id": "ou_dave", "sender_type": "user"},
                    "body": {
                        "content": serde_json::json!({
                            "title": "嵌套富文本",
                            "content": [[{"tag": "text", "text": "嵌套内容"}]]
                        }).to_string()
                    },
                    "create_time": "1710000006000"
                }
            ]
        }
    })
    .to_string();
    let body: &'static str = Box::leak(payload.into_boxed_str());
    let (base_url, task) = spawn_message_api(body).await;
    let message = FeishuProvider::new()
        .fetch_message(&config(base_url), "om_root_mf")
        .await
        .expect("fetch expanded merge_forward");

    assert_eq!(message.msg_type, "merge_forward");
    assert!(message.text.contains("[合并转发消息（共 5 条子消息）]"));
    let pos_first = message.text.find("先看第一条消息").expect("first child");
    let pos_second = message.text.find("构建报告").expect("second child");
    assert!(
        pos_first < pos_second,
        "children must be sorted by create_time"
    );
    assert!(message.text.contains("cli_bot (bot)"));
    assert!(message.text.contains("CI 全部通过"));
    assert!(message.text.contains("[嵌套合并转发]"));
    assert!(message.text.contains("嵌套富文本"));
    assert!(message.text.contains("嵌套内容"));

    assert_eq!(message.images.len(), 1);
    assert_eq!(message.images[0].file_key, "img_v3_child");
    assert_eq!(
        message.images[0].source_message_id.as_deref(),
        Some("om_child_3")
    );
    assert_eq!(message.files.len(), 1);
    assert_eq!(message.files[0].file_key, "file_v3_child");
    assert_eq!(message.files[0].name.as_deref(), Some("trace.log"));
    assert_eq!(
        message.files[0].source_message_id.as_deref(),
        Some("om_child_4")
    );

    // Persisted raw_content snapshot allows group_context to recover child attachments later.
    let (re_images, re_files) =
        parse_feishu_message_attachments("merge_forward", &message.raw_content);
    assert_eq!(re_images.len(), 1);
    assert_eq!(
        re_images[0].source_message_id.as_deref(),
        Some("om_child_3")
    );
    assert_eq!(re_files.len(), 1);
    assert_eq!(re_files[0].source_message_id.as_deref(), Some("om_child_4"));
    task.abort();
}

#[tokio::test]
async fn fetch_message_merge_forward_retries_cardkit_child_and_handles_empty_children() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Empty merge_forward fallback
    let (empty_url, empty_task) = spawn_message_api(
        r#"{"code":0,"data":{"items":[{"message_id":"om_empty_mf","chat_id":"oc_group","msg_type":"merge_forward","sender":{"id":"ou_sender","sender_type":"user"},"body":{"content":"Merged and Forwarded Message"}}]}}"#,
    )
    .await;
    let empty = FeishuProvider::new()
        .fetch_message(&config(empty_url), "om_empty_mf")
        .await
        .expect("empty merge_forward fallback");
    assert_eq!(empty.text, "[合并转发消息（暂无可读取的子消息）]");
    assert!(empty.images.is_empty());
    assert!(empty.files.is_empty());
    empty_task.abort();

    // 2. Deleted message
    let (del_url, del_task) = spawn_message_api(
        r#"{"code":0,"data":{"items":[{"message_id":"om_del","chat_id":"oc_group","msg_type":"text","deleted":true,"sender":{"id":"ou_sender","sender_type":"user"},"body":{"content":""}}]}}"#,
    )
    .await;
    let deleted = FeishuProvider::new()
        .fetch_message(&config(del_url), "om_del")
        .await
        .expect("deleted message fallback");
    assert_eq!(deleted.text, "[已撤回/删除的消息]");
    del_task.abort();

    // 3. Merge forward containing an unexpanded CardKit child triggers fallback retry
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let server_reads = Arc::clone(&reads);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let reads = Arc::clone(&server_reads);
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let reads = Arc::clone(&reads);
                    async move {
                        let body = if request
                            .uri()
                            .path()
                            .ends_with("/auth/v3/tenant_access_token/internal")
                        {
                            r#"{"code":0,"tenant_access_token":"token","expire":7200}"#
                        } else if reads.fetch_add(1, Ordering::SeqCst) == 0 {
                            r#"{"code":0,"data":{"items":[{"message_id":"om_mf_ck","chat_id":"oc_group","msg_type":"merge_forward","body":{"content":"Merged and Forwarded Message"}},{"message_id":"om_ck_child","upper_message_id":"om_mf_ck","chat_id":"oc_group","msg_type":"interactive","sender":{"id":"cli_app","sender_type":"app"},"body":{"content":"{\"card_id\":\"AAq9child\"}"}}]}}"#
                        } else {
                            r#"{"code":0,"data":{"items":[{"message_id":"om_mf_ck","chat_id":"oc_group","msg_type":"merge_forward","body":{"content":"Merged and Forwarded Message"}},{"message_id":"om_ck_child","upper_message_id":"om_mf_ck","chat_id":"oc_group","msg_type":"interactive","sender":{"id":"cli_app","sender_type":"app"},"body":{"content":"{\"title\":\"可见卡片\",\"elements\":[[{\"tag\":\"text\",\"text\":\"展开后正文\"}]]}"}}]}}"#
                        };
                        Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from_static(
                            body.as_bytes(),
                        ))))
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    let mf = FeishuProvider::new()
        .fetch_message(&config(format!("http://{address}/open-apis")), "om_mf_ck")
        .await
        .expect("fetch merge_forward with cardkit child");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert!(mf.text.contains("可见卡片"));
    assert!(mf.text.contains("展开后正文"));
    task.abort();
}

#[test]
fn merge_forward_handles_deleted_root_empty_nested_depth_limit_and_card_links() {
    let deleted_root = parse_items(
        "om_del_mf",
        &[serde_json::json!({
            "message_id": "om_del_mf",
            "chat_id": "oc_g",
            "msg_type": "merge_forward",
            "deleted": true,
            "body": {"content": ""}
        })],
    )
    .unwrap();
    assert_eq!(deleted_root.text, "[已撤回/删除的消息]");

    let items = vec![
        serde_json::json!({
            "message_id": "om_root",
            "chat_id": "oc_g",
            "msg_type": "merge_forward",
            "body": {"content": "Merged and Forwarded Message"}
        }),
        serde_json::json!({
            "message_id": "om_nested_empty",
            "upper_message_id": "om_root",
            "msg_type": "merge_forward",
            "sender": {"id": "ou_1", "sender_type": "user"},
            "body": {"content": "Merged and Forwarded Message"}
        }),
        serde_json::json!({
            "message_id": "om_mention_child",
            "upper_message_id": "om_root",
            "msg_type": "text",
            "sender": {"id": "ou_1", "sender_type": "user"},
            "mentions": [{"key": "@_user_1", "id": "ou_a", "name": "Alice"}],
            "body": {"content": r#"{"text":"@_user_1 hi"}"#}
        }),
        serde_json::json!({
            "message_id": "om_empty_child",
            "upper_message_id": "om_root",
            "msg_type": "image",
            "sender": {"id": "ou_2", "sender_type": "user"},
            "body": {"content": "{}"}
        }),
    ];
    let parsed = parse_items("om_root", &items).unwrap();
    assert!(parsed.text.contains("[嵌套合并转发（无子消息）]"));
    assert!(parsed.text.contains("[image]"));
    assert!(parsed.mentions.is_empty());
    assert!(parsed.text.contains("ou_a"));

    let mut deep_items = vec![serde_json::json!({
        "message_id": "mf_0",
        "chat_id": "oc_g",
        "msg_type": "merge_forward",
        "body": {"content": "Merged and Forwarded Message"}
    })];
    for level in 1..=10 {
        deep_items.push(serde_json::json!({
            "message_id": format!("mf_{level}"),
            "upper_message_id": format!("mf_{}", level - 1),
            "msg_type": "merge_forward",
            "sender": {"id": "ou_deep", "sender_type": "user"},
            "body": {"content": "Merged and Forwarded Message"}
        }));
    }
    let deep = parse_items("mf_0", &deep_items).unwrap();
    assert!(deep.text.contains("[嵌套转发未展开]"));

    let card = serde_json::json!({
        "elements": [[
            {"tag": "a", "text": "Docs", "href": "https://docs.example"},
            {"tag": "a", "text": "https://same.example", "href": "https://same.example"},
            {"tag": "a", "href": "https://href-only.example"},
            {"tag": "at", "user_name": "Alice"},
            {"tag": "at", "user_id": "@_user_2"}
        ]]
    });
    let card_text = extract_card_text(&card);
    assert!(card_text.contains("[Docs](https://docs.example)"));
    assert!(card_text.contains("https://same.example"));
    assert!(card_text.contains("https://href-only.example"));
    assert!(card_text.contains("Alice"));
    assert!(card_text.contains("@_user_2"));
}

#[test]
fn feishu_forward_excerpt_never_restores_a_deleted_child() {
    let root = json!({"message_id":"root", "msg_type":"merge_forward","body":{"content":{"text":"private excerpt"}}});
    let child = json!({"message_id":"gone","upper_message_id":"root","msg_type":"text","deleted":true,"body":{"content":{"text":"private child"}}});
    let message = parse_items("root", &[root.clone(), child]).unwrap();
    assert!(message.text.contains("撤回"));
    assert!(!message.text.contains("private"));
    assert_eq!(
        parse_items("root", &[root]).unwrap().text,
        "private excerpt"
    );
}

#[tokio::test]
async fn fetch_thread_messages_paginates_deduplicates_and_hydrates_cards_and_forwards() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let list_calls = Arc::new(AtomicUsize::new(0));
    let server_list_calls = Arc::clone(&list_calls);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let list_calls = Arc::clone(&server_list_calls);
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let list_calls = Arc::clone(&list_calls);
                    async move {
                        let path = request.uri().path();
                        let query = request.uri().query().unwrap_or_default();
                        let body = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                            r#"{"code":0,"tenant_access_token":"token","expire":7200}"#.to_string()
                        } else if path.ends_with("/im/v1/messages") {
                            assert!(query.contains("container_id_type=thread"));
                            assert!(query.contains("container_id=omt_thread_1"));
                            assert!(query.contains("sort_type=ByCreateTimeAsc"));
                            let page = list_calls.fetch_add(1, Ordering::SeqCst);
                            if page == 0 {
                                assert!(!query.contains("page_token="));
                                serde_json::json!({
                                    "code": 0,
                                    "data": {
                                        "has_more": true,
                                        "page_token": "tok_page_2",
                                        "items": [
                                            {
                                                "message_id": "om_root",
                                                "chat_id": "oc_group",
                                                "msg_type": "text",
                                                "sender": {"id": "ou_alice", "sender_type": "user"},
                                                "body": {"content": r#"{"text":"需求背景：修复话题空消息"}"#},
                                                "create_time": "100"
                                            },
                                            {
                                                "message_id": "om_cardkit",
                                                "chat_id": "oc_group",
                                                "msg_type": "interactive",
                                                "sender": {"id": "cli_bot", "sender_type": "app"},
                                                "body": {"content": r#"{"card_id":"AAq9_thread"}"#},
                                                "create_time": "200"
                                            },
                                            {
                                                "message_id": "om_mf",
                                                "chat_id": "oc_group",
                                                "msg_type": "merge_forward",
                                                "sender": {"id": "ou_bob", "sender_type": "user"},
                                                "body": {"content": "Merged and Forwarded Message"},
                                                "create_time": "300"
                                            },
                                            {
                                                "message_id": "om_deleted",
                                                "chat_id": "oc_group",
                                                "msg_type": "text",
                                                "deleted": true,
                                                "sender": {"id": "ou_carol", "sender_type": "user"},
                                                "body": {"content": ""},
                                                "create_time": "350"
                                            },
                                            {
                                                "chat_id": "oc_group",
                                                "msg_type": "text",
                                                "body": {"content": r#"{"text":"missing id skipped"}"#}
                                            }
                                        ]
                                    }
                                })
                                .to_string()
                            } else {
                                assert!(query.contains("page_token=tok_page_2"));
                                serde_json::json!({
                                    "code": 0,
                                    "data": {
                                        "has_more": false,
                                        "items": [
                                            {
                                                "message_id": "om_root",
                                                "chat_id": "oc_group",
                                                "msg_type": "text",
                                                "sender": {"id": "ou_alice", "sender_type": "user"},
                                                "body": {"content": r#"{"text":"duplicate ignored"}"#},
                                                "create_time": "100"
                                            },
                                            {
                                                "message_id": "om_file",
                                                "chat_id": "oc_group",
                                                "msg_type": "file",
                                                "sender": {"id": "ou_dave", "sender_type": "user"},
                                                "body": {"content": r#"{"file_key":"file_v3_1","file_name":"error.log","file_size":99}"#},
                                                "create_time": "400"
                                            },
                                            {
                                                "message_id": "om_mention",
                                                "chat_id": "oc_group",
                                                "msg_type": "text",
                                                "sender": {"id": "ou_eve", "sender_type": "user"},
                                                "mentions": [{"key": "@_user_1", "id": "ou_alice", "id_type": "open_id", "name": "Alice"}],
                                                "body": {"content": r#"{"text":"@_user_1 看下日志"}"#},
                                                "create_time": "500"
                                            }
                                        ]
                                    }
                                })
                                .to_string()
                            }
                        } else if path.ends_with("/im/v1/messages/om_cardkit") {
                            if query.contains("card_msg_content_type") {
                                r#"{"code":0,"data":{"items":[{"message_id":"om_cardkit","chat_id":"oc_group","msg_type":"interactive","sender":{"id":"cli_bot","sender_type":"app"},"body":{"content":"{\"card_id\":\"AAq9_thread\"}"},"create_time":"200"}]}}"#.to_string()
                            } else {
                                r#"{"code":0,"data":{"items":[{"message_id":"om_cardkit","chat_id":"oc_group","msg_type":"interactive","sender":{"id":"cli_bot","sender_type":"app"},"body":{"content":"{\"schema\":\"2.0\",\"body\":{\"elements\":[{\"tag\":\"markdown\",\"content\":\"卡片展开内容\"}]}}"},"create_time":"200"}]}}"#.to_string()
                            }
                        } else if path.ends_with("/im/v1/messages/om_mf") {
                            r#"{"code":0,"data":{"items":[{"message_id":"om_mf","chat_id":"oc_group","msg_type":"merge_forward","sender":{"id":"ou_bob","sender_type":"user"},"body":{"content":"Merged and Forwarded Message"},"create_time":"300"},{"message_id":"om_mf_child","upper_message_id":"om_mf","chat_id":"oc_group","msg_type":"text","sender":{"id":"ou_bob","sender_type":"user"},"body":{"content":"{\"text\":\"合并转发子消息\"}"},"create_time":"290"}]}}"#.to_string()
                        } else {
                            r#"{"code":404,"msg":"unexpected"}"#.to_string()
                        };
                        Ok::<_, hyper::Error>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("Content-Type", "application/json")
                                .body(Full::new(Bytes::from(body)))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });

    let result = FeishuProvider::new()
        .fetch_thread_messages(
            &config(format!("http://{address}/open-apis")),
            "omt_thread_1",
            DEFAULT_THREAD_FETCH_MAX_MESSAGES,
        )
        .await
        .expect("fetch thread messages across pages");
    assert_eq!(list_calls.load(Ordering::SeqCst), 2);
    assert!(!result.truncated);
    let ids: Vec<&str> = result
        .messages
        .iter()
        .map(|m| m.message_id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "om_root",
            "om_cardkit",
            "om_mf",
            "om_deleted",
            "om_file",
            "om_mention"
        ]
    );
    assert_eq!(result.messages[0].text, "需求背景：修复话题空消息");
    assert_eq!(result.messages[1].text, "卡片展开内容");
    assert!(result.messages[2].text.contains("合并转发子消息"));
    assert_eq!(result.messages[3].text, "[已撤回/删除的消息]");
    assert_eq!(result.messages[4].files.len(), 1);
    assert_eq!(
        result.messages[4].files[0].name.as_deref(),
        Some("error.log")
    );
    assert_eq!(result.messages[5].mentions.len(), 1);
    task.abort();
}

#[tokio::test]
async fn fetch_thread_messages_enforces_limits_truncation_hydration_fallback_and_errors() {
    let provider = FeishuProvider::new();
    let closed = config("http://127.0.0.1:9/open-apis".to_string());
    assert!(provider
        .fetch_thread_messages(&closed, "   ", 10)
        .await
        .expect_err("blank thread id must fail")
        .to_string()
        .contains("thread_id is empty"));

    for (body, expected) in [
        ("not-json", "response parse failed"),
        (
            r#"{"code":230027,"msg":"Lack of necessary permissions"}"#,
            "im:message.group_msg",
        ),
        (r#"{"code":77,"msg":"thread error"}"#, "code=77"),
        (
            r#"{"code":0,"data":{"name":"missing-items"}}"#,
            "missing data.items",
        ),
    ] {
        let body = Box::leak(body.to_string().into_boxed_str());
        let (base_url, task) = spawn_message_api(body).await;
        let error = provider
            .fetch_thread_messages(&config(base_url), "omt_err", 10)
            .await
            .expect_err("error fixture must fail")
            .to_string();
        assert!(error.contains(expected), "unexpected error: {error}");
        task.abort();
    }

    // Truncation by max_messages limit and hydration resilience (chat mismatch & failure)
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| async move {
                    let path = request.uri().path();
                    let body = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                        r#"{"code":0,"tenant_access_token":"token","expire":7200}"#
                    } else if path.ends_with("/im/v1/messages") {
                        r#"{"code":0,"data":{"has_more":true,"page_token":"p2","items":[{"message_id":"om_mismatch","chat_id":"oc_group","msg_type":"merge_forward","body":{"content":"Merged"}},{"message_id":"om_fail_hydrate","chat_id":"oc_group","msg_type":"interactive","body":{"content":"{\"card_id\":\"c1\"}"}},{"message_id":"om_over_limit","chat_id":"oc_group","msg_type":"text","body":{"content":"{\"text\":\"overflow\"}"}}]}}"#
                    } else if path.ends_with("/im/v1/messages/om_mismatch") {
                        r#"{"code":0,"data":{"items":[{"message_id":"om_mismatch","chat_id":"oc_other","msg_type":"merge_forward","body":{"content":"Merged"}}]}}"#
                    } else {
                        r#"{"code":500,"msg":"hydrate failed"}"#
                    };
                    Ok::<_, hyper::Error>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("Content-Type", "application/json")
                            .body(Full::new(Bytes::from_static(body.as_bytes())))
                            .unwrap(),
                    )
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    let truncated = provider
        .fetch_thread_messages(&config(format!("http://{address}/open-apis")), "omt_cap", 2)
        .await
        .expect("fetch capped thread messages");
    assert!(truncated.truncated);
    assert_eq!(truncated.messages.len(), 2);
    assert_eq!(truncated.messages[0].message_id, "om_mismatch");
    assert_eq!(truncated.messages[1].message_id, "om_fail_hydrate");
    task.abort();

    // Closed server after cached token triggers thread list request network error
    let token_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token_addr = token_listener.local_addr().unwrap();
    let token_task = tokio::spawn(async move {
        if let Ok((stream, _)) = token_listener.accept().await {
            let service = service_fn(|_: Request<Incoming>| async move {
                Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from_static(
                    br#"{"code":0,"tenant_access_token":"cached_tok","expire":7200}"#,
                ))))
            });
            let _ = http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        }
    });
    let mut cfg = config(format!("http://{token_addr}/open-apis"));
    cfg.app_id = Some("cli_net_err".to_string());
    let _ = provider.fetch_thread_messages(&cfg, "omt_net", 10).await;
    token_task.abort();
    let net_err = provider
        .fetch_thread_messages(&cfg, "omt_net", 10)
        .await
        .expect_err("closed endpoint after cached token must fail")
        .to_string();
    assert!(
        net_err.contains("thread messages request failed")
            || net_err.contains("token request failed")
    );
}
#[tokio::test]
async fn fetch_container_messages_parses_user_dsl_without_hydration_and_hydrates_pure_downgrade_card(
) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dsl_card_content = json!({
        "elements": [[
            {"image_key": "img_v3_downgrade_skip", "tag": "img"},
            {"tag": "text", "text": "请升级至最新版本客户端，以查看内容"}
        ]],
        "title": null,
        "user_dsl": json!({
            "schema": "2.0",
            "header": {"title": {"tag": "plain_text", "content": "告警通知"}},
            "body": {"elements": [
                {"tag": "markdown", "content": "<at id=ou_oncall mention_key=@_user_1></at> CPU 超过 90%"},
                {"tag": "img", "img_key": "img_v3_cpu_graph"}
            ]}
        }).to_string()
    });
    let pure_downgrade_content = json!({
        "elements": [[
            {"image_key": "img_v3_stub_only", "tag": "img"},
            {"tag": "text", "text": "请升级至最新版本客户端，以查看内容"}
        ]],
        "title": null
    });
    let hydrated_card_content = json!({
        "schema": "2.0",
        "header": {"title": {"tag": "plain_text", "content": "补全后的卡片"}},
        "body": {"elements": [{"tag": "markdown", "content": "真实业务结论"}]}
    });

    let list_body = json!({
        "code": 0,
        "data": {
            "has_more": false,
            "items": [
                {
                    "message_id": "om_with_dsl",
                    "chat_id": "oc_card2",
                    "msg_type": "interactive",
                    "sender": {"id": "cli_bot", "sender_type": "app"},
                    "mentions": [{"key": "@_user_1", "id": "ou_oncall", "name": "Oncall"}],
                    "body": {"content": dsl_card_content.to_string()},
                    "create_time": "100"
                },
                {
                    "message_id": "om_pure_downgrade",
                    "chat_id": "oc_card2",
                    "msg_type": "interactive",
                    "sender": {"id": "cli_bot", "sender_type": "app"},
                    "body": {"content": pure_downgrade_content.to_string()},
                    "create_time": "200"
                }
            ]
        }
    })
    .to_string();
    let hydrate_body = json!({
        "code": 0,
        "data": {
            "items": [{
                "message_id": "om_pure_downgrade",
                "chat_id": "oc_card2",
                "msg_type": "interactive",
                "sender": {"id": "cli_bot", "sender_type": "app"},
                "body": {"content": hydrated_card_content.to_string()},
                "create_time": "200"
            }]
        }
    })
    .to_string();

    let dsl_hydrate_calls = Arc::new(AtomicUsize::new(0));
    let pure_hydrate_calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server_dsl_calls = Arc::clone(&dsl_hydrate_calls);
    let server_pure_calls = Arc::clone(&pure_hydrate_calls);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let list_body = list_body.clone();
            let hydrate_body = hydrate_body.clone();
            let dsl_calls = Arc::clone(&server_dsl_calls);
            let pure_calls = Arc::clone(&server_pure_calls);
            tokio::spawn(async move {
                let service = service_fn(move |request: Request<Incoming>| {
                    let list_body = list_body.clone();
                    let hydrate_body = hydrate_body.clone();
                    let dsl_calls = Arc::clone(&dsl_calls);
                    let pure_calls = Arc::clone(&pure_calls);
                    async move {
                        let path = request.uri().path();
                        let body = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                            r#"{"code":0,"tenant_access_token":"tok","expire":7200}"#.to_string()
                        } else if path.ends_with("/im/v1/messages") {
                            list_body
                        } else if path.ends_with("/im/v1/messages/om_with_dsl") {
                            dsl_calls.fetch_add(1, Ordering::SeqCst);
                            r#"{"code":500,"msg":"should not hydrate card with user_dsl"}"#
                                .to_string()
                        } else if path.ends_with("/im/v1/messages/om_pure_downgrade") {
                            pure_calls.fetch_add(1, Ordering::SeqCst);
                            hydrate_body
                        } else {
                            r#"{"code":404,"msg":"unexpected"}"#.to_string()
                        };
                        Ok::<_, hyper::Error>(Response::new(Full::new(Bytes::from(body))))
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });

    let page = FeishuProvider::new()
        .fetch_container_messages(
            &config(format!("http://{address}/open-apis")),
            &FeishuContainerMessagesQuery {
                container_id_type: "chat",
                container_id: "oc_card2",
                ..Default::default()
            },
        )
        .await
        .expect("fetch chat messages");
    task.abort();

    assert_eq!(dsl_hydrate_calls.load(Ordering::SeqCst), 0);
    assert_eq!(pure_hydrate_calls.load(Ordering::SeqCst), 1);
    assert_eq!(page.messages.len(), 2);

    let first = &page.messages[0];
    assert_eq!(first.message_id, "om_with_dsl");
    assert_eq!(first.text, "告警通知\n@_user_1 CPU 超过 90%\n[卡片图片]");
    assert_eq!(first.images.len(), 1);
    assert_eq!(first.images[0].file_key, "img_v3_cpu_graph");

    let second = &page.messages[1];
    assert_eq!(second.message_id, "om_pure_downgrade");
    assert_eq!(second.text, "补全后的卡片\n真实业务结论");
    assert!(second.images.is_empty());

    // Confirm inbound event normalization produces the exact same output as container read.
    let inbound_raw = json!({
        "header": {"event_id": "evt_same", "event_type": "im.message.receive_v1"},
        "event": {
            "message": {
                "message_id": "om_with_dsl",
                "chat_id": "oc_card2",
                "message_type": "interactive",
                "content": dsl_card_content.to_string(),
                "mentions": [{"key": "@_user_1", "id": {"open_id": "ou_oncall"}, "name": "Oncall"}]
            },
            "sender": {"sender_id": {"open_id": "cli_bot"}, "sender_type": "app"}
        }
    });
    let inbound = normalize_feishu_event(&inbound_raw, "p")
        .expect("inbound event")
        .message
        .expect("inbound message");
    assert_eq!(inbound.text, first.text);
    assert_eq!(
        inbound
            .images
            .iter()
            .map(|i| &i.file_key)
            .collect::<Vec<_>>(),
        first.images.iter().map(|i| &i.file_key).collect::<Vec<_>>()
    );
}

#[test]
fn merge_forward_child_card_with_user_dsl_renders_mentions_and_keeps_only_business_images() {
    let child_card = json!({
        "elements": [[
            {"image_key": "img_v3_downgrade_child", "tag": "img"},
            {"tag": "text", "text": "请升级至最新版本客户端，以查看内容"}
        ]],
        "title": null,
        "user_dsl": json!({
            "schema": "2.0",
            "header": {"title": {"tag": "plain_text", "content": "转发卡片"}},
            "body": {"elements": [
                {"tag": "markdown", "content": "<at id=ou_bob mention_key=@_user_1></at> 请查看 ![chart](img_v3_child_biz)"}
            ]}
        }).to_string()
    });
    let root = json!({"message_id": "mf_root", "chat_id": "oc_chat", "msg_type": "merge_forward"});
    let child = json!({
        "message_id": "om_child_card",
        "upper_message_id": "mf_root",
        "chat_id": "oc_chat",
        "msg_type": "interactive",
        "sender": {"id": "cli_bot", "sender_type": "app"},
        "mentions": [{"key": "@_user_1", "id": "ou_bob", "name": "Bob"}],
        "body": {"content": child_card.to_string()}
    });
    let parsed = parse_items("mf_root", &[root, child]).expect("parse merge_forward with card2");
    assert!(parsed.text.contains("转发卡片"));
    assert!(parsed.text.contains("<at id=ou_bob>Bob</at> 请查看"));
    assert!(!parsed.text.contains("请升级至最新版本客户端"));
    assert_eq!(parsed.images.len(), 1);
    assert_eq!(parsed.images[0].file_key, "img_v3_child_biz");
    assert_eq!(
        parsed.images[0].source_message_id.as_deref(),
        Some("om_child_card")
    );
}
