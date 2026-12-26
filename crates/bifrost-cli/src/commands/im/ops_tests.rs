use super::*;
use wiremock::matchers::{body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn mock_host_port(server: &MockServer) -> (String, u16) {
    let url = server.uri();
    let rest = url.strip_prefix("http://").expect("wiremock uses http URL");
    let (host, port) = rest.split_once(':').expect("host:port");
    (host.to_string(), port.parse::<u16>().expect("port"))
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|v| (*v).to_string()).collect()
}

async fn mount_single_feishu_provider(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/providers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": "feishu-main",
                "provider_type": "feishu",
                "display_name": "Feishu Main",
                "enabled": true
            },
            {
                "id": "weixin-main",
                "provider_type": "weixin",
                "display_name": "Weixin",
                "enabled": true
            }
        ])))
        .mount(server)
        .await;
}

#[tokio::test]
async fn im_recall_cli_succeeds_and_surfaces_guardrail_errors() {
    let server = MockServer::start().await;
    mount_single_feishu_provider(&server).await;

    Mock::given(method("DELETE"))
        .and(path("/_bifrost/api/im-gateway/messages/om_self"))
        .and(query_param("provider_id", "feishu-main"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "provider_id": "feishu-main",
            "message_id": "om_self",
            "recalled": true,
            "verified_sender": "self_bot"
        })))
        .mount(&server)
        .await;

    Mock::given(method("DELETE"))
        .and(path("/_bifrost/api/im-gateway/messages/om_other"))
        .and(query_param("provider_id", "feishu-main"))
        .and(query_param("allow_non_self", "true"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "status": "rejected",
            "recalled": false,
            "error": "Non-self recall is disabled"
        })))
        .mount(&server)
        .await;

    let (host, port) = mock_host_port(&server);
    handle_im_command(&host, port, &s(&["recall", "om_self"])).unwrap();
    handle_im_command(&host, port, &s(&["recall", "om_self", "--format", "json"])).unwrap();

    let err = handle_im_command(
        &host,
        port,
        &s(&[
            "recall",
            "om_other",
            "--provider",
            "feishu-main",
            "--allow-non-self",
            "--format",
            "json",
        ]),
    )
    .unwrap_err();
    assert!(err.to_string().contains("403"));
    assert!(handle_im_command(&host, port, &s(&["recall"])).is_err());
    assert!(handle_im_command(&host, port, &s(&["recall", "om_self", "--bad"])).is_err());
}

#[tokio::test]
async fn im_edit_cli_supports_text_post_files_and_cards() {
    let server = MockServer::start().await;
    mount_single_feishu_provider(&server).await;

    Mock::given(method("PATCH"))
        .and(path("/_bifrost/api/im-gateway/messages/om_e1"))
        .and(body_partial_json(json!({"provider_id": "feishu-main"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "provider_id": "feishu-main",
            "message_id": "om_e1",
            "kind": "post",
            "updated": true
        })))
        .mount(&server)
        .await;

    let temp = tempfile::tempdir().unwrap();
    let post_file = temp.path().join("edit.md");
    std::fs::write(&post_file, "**edited**").unwrap();
    let card_file = temp.path().join("card.json");
    std::fs::write(&card_file, r#"{"elements":[]}"#).unwrap();

    let (host, port) = mock_host_port(&server);
    handle_im_command(&host, port, &s(&["edit", "om_e1", "--text", "plain"])).unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["edit", "om_e1", "--post", "**md**", "--format", "json"]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["edit", "om_e1", "--post-file", post_file.to_str().unwrap()]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["edit", "om_e1", "--card-json", r#"{"elements":[]}"#]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["edit", "om_e1", "--card-file", card_file.to_str().unwrap()]),
    )
    .unwrap();

    // Mutually exclusive / missing content errors
    assert!(handle_im_command(&host, port, &s(&["edit", "om_e1"])).is_err());
    assert!(handle_im_command(
        &host,
        port,
        &s(&["edit", "om_e1", "--text", "a", "--post", "b"])
    )
    .is_err());
    assert!(handle_im_command(&host, port, &s(&["edit", "om_e1", "--card-json", "{bad"])).is_err());
}

#[tokio::test]
async fn im_reaction_and_read_cli_commands() {
    let server = MockServer::start().await;
    mount_single_feishu_provider(&server).await;

    Mock::given(method("POST"))
        .and(path("/_bifrost/api/im-gateway/messages/om_r1/reactions"))
        .and(body_partial_json(json!({"emoji_type": "EYES"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "reaction_id": "rx_1"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/messages/om_r1/reactions"))
        .and(query_param("emoji", "EYES"))
        .and(query_param("self_only", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "items": [{
                "reaction_id": "rx_1",
                "emoji_type": "EYES",
                "operator_type": "app",
                "operator_id": "cli_test"
            }],
            "has_more": false
        })))
        .mount(&server)
        .await;

    Mock::given(method("DELETE"))
        .and(path(
            "/_bifrost/api/im-gateway/messages/om_r1/reactions/rx_1",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "reaction_id": "rx_1",
            "deleted": true
        })))
        .mount(&server)
        .await;

    Mock::given(method("DELETE"))
        .and(path("/_bifrost/api/im-gateway/messages/om_r1/reactions"))
        .and(query_param("emoji", "EYES"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "reaction_id": "rx_1",
            "deleted": true
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/messages/om_read_1"))
        .and(query_param("expand_forward", "true"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "message": {
                "message_id": "om_read_1",
                "chat_id": "oc_1",
                "sender_id": "ou_1",
                "sender_type": "user",
                "msg_type": "text",
                "text": "hello world",
                "create_time": 1700000000000i64
            }
        })))
        .mount(&server)
        .await;

    let (host, port) = mock_host_port(&server);
    handle_im_command(
        &host,
        port,
        &s(&["reaction", "add", "om_r1", "--emoji", "EYES"]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "reaction",
            "list",
            "om_r1",
            "--emoji",
            "EYES",
            "--self-only",
        ]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["reaction", "delete", "om_r1", "--reaction-id", "rx_1"]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "reaction", "delete", "om_r1", "--emoji", "EYES", "--format", "json",
        ]),
    )
    .unwrap();
    assert!(handle_im_command(
        &host,
        port,
        &s(&[
            "reaction",
            "delete",
            "om_r1",
            "--reaction-id",
            "rx_1",
            "--emoji",
            "EYES"
        ])
    )
    .is_err());

    handle_im_command(&host, port, &s(&["read", "om_read_1", "--expand-forward"])).unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["read", "om_read_1", "--format", "json-pretty"]),
    )
    .unwrap();
}

#[tokio::test]
async fn im_history_pin_chat_media_forward_and_provider_scopes_cli() {
    let server = MockServer::start().await;
    mount_single_feishu_provider(&server).await;

    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/chats/oc_1/messages"))
        .and(query_param("limit", "20"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "messages": [{
                "message_id": "om_h1",
                "msg_type": "text",
                "sender_id": "ou_1",
                "create_time": 1700000000000i64,
                "text": "history line"
            }],
            "has_more": true,
            "page_token": "pt2"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/threads/omt_1/messages"))
        .and(query_param("limit", "50"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "messages": [],
            "has_more": false
        })))
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/_bifrost/api/im-gateway/pins"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "pin": {"message_id": "om_p1"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/pins"))
        .and(query_param("chat_id", "oc_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "items": [{"message_id": "om_p1", "operator_id": "cli_1", "create_time": "1700"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/_bifrost/api/im-gateway/pins/om_p1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "success"})))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/chats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "items": [{"chat_id": "oc_1", "name": "Ops", "external": false}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/chats/oc_1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "chat": {"chat_id": "oc_1", "name": "Ops", "chat_mode": "group", "external": false}
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/chats/oc_1/members"))
        .and(query_param("contains", "ou_alice"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "is_member": true,
            "items": [{"member_id": "ou_alice", "name": "Alice"}]
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/_bifrost/api/im-gateway/messages/om_m1/resources/fk_1",
        ))
        .and(query_param("type", "image"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "image/png")
                .set_body_bytes(b"\x89PNG-cli-test".to_vec()),
        )
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/_bifrost/api/im-gateway/messages/forward"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "mode": "single",
            "destination": "chat_id:oc_dst",
            "message_id": "om_f1"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/_bifrost/api/im-gateway/messages/merge-forward"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "mode": "merge",
            "destination": "target:oncall",
            "message_id": "om_f2"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/_bifrost/api/im-gateway/threads/omt_1/forward"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "mode": "thread",
            "destination": "owner",
            "message_id": "om_f3"
        })))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path(
            "/_bifrost/api/im-gateway/providers/feishu-main/scopes",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "provider_id": "feishu-main",
            "app_id": "cli_1",
            "granted_count": 1,
            "ungranted_count": 1,
            "granted": [{"scope_name": "im:message", "grant_status": 1}],
            "ungranted": [{"scope_name": "im:message:recall", "grant_status": 0}]
        })))
        .mount(&server)
        .await;

    let (host, port) = mock_host_port(&server);

    // History messages
    handle_im_command(
        &host,
        port,
        &s(&["history", "messages", "--chat-id", "oc_1", "--sort", "desc"]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "history",
            "messages",
            "--thread-id",
            "omt_1",
            "--limit",
            "50",
            "--format",
            "json",
        ]),
    )
    .unwrap();
    assert!(handle_im_command(
        &host,
        port,
        &s(&["history", "messages", "--chat-id", "oc_1", "--limit", "101"])
    )
    .is_err());
    assert!(handle_im_command(
        &host,
        port,
        &s(&[
            "history",
            "messages",
            "--chat-id",
            "oc_1",
            "--thread-id",
            "omt_1"
        ])
    )
    .is_err());

    // Pin
    handle_im_command(&host, port, &s(&["pin", "add", "om_p1"])).unwrap();
    handle_im_command(&host, port, &s(&["pin", "list", "--chat-id", "oc_1"])).unwrap();
    handle_im_command(&host, port, &s(&["pin", "delete", "om_p1"])).unwrap();

    // Chat
    handle_im_command(&host, port, &s(&["chat", "list"])).unwrap();
    handle_im_command(&host, port, &s(&["chat", "info", "oc_1"])).unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["chat", "members", "oc_1", "--contains", "ou_alice"]),
    )
    .unwrap();

    // Media download
    let temp = tempfile::tempdir().unwrap();
    let out_file = temp.path().join("nested/photo.png");
    handle_im_command(
        &host,
        port,
        &s(&[
            "media",
            "download",
            "om_m1",
            "--file-key",
            "fk_1",
            "--type",
            "image",
            "--out",
            out_file.to_str().unwrap(),
        ]),
    )
    .unwrap();
    assert_eq!(std::fs::read(&out_file).unwrap(), b"\x89PNG-cli-test");
    assert!(handle_im_command(
        &host,
        port,
        &s(&[
            "media",
            "download",
            "om_m1",
            "--file-key",
            "fk_1",
            "--type",
            "image",
            "--out",
            "-"
        ])
    )
    .is_err());

    // Forward (3 modes)
    handle_im_command(&host, port, &s(&["forward", "om_1", "--chat-id", "oc_dst"])).unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["forward", "--merge", "om_1", "om_2", "--target", "oncall"]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["forward", "--thread", "omt_1", "--owner"]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "forward",
            "om_1",
            "--receive-id-type",
            "open_id",
            "--receive-id",
            "ou_1",
            "--format",
            "json",
        ]),
    )
    .unwrap();
    assert!(handle_im_command(&host, port, &s(&["forward", "om_1"])).is_err());

    // Provider scopes
    handle_im_command(&host, port, &s(&["provider", "scopes", "feishu-main"])).unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "provider",
            "scopes",
            "feishu-main",
            "--format",
            "json-pretty",
        ]),
    )
    .unwrap();

    // Context help smoke tests (do not require server)
    for help_args in [
        &["--help"][..],
        &["send", "--help"][..],
        &["recall", "--help"][..],
        &["edit", "--help"][..],
        &["reaction", "--help"][..],
        &["reaction", "add", "--help"][..],
        &["reaction", "list", "--help"][..],
        &["reaction", "delete", "--help"][..],
        &["read", "--help"][..],
        &["history", "--help"][..],
        &["history", "messages", "--help"][..],
        &["messages", "--help"][..],
        &["messages", "list", "--help"][..],
        &["pin", "--help"][..],
        &["pin", "add", "--help"][..],
        &["pin", "delete", "--help"][..],
        &["pin", "list", "--help"][..],
        &["chat", "--help"][..],
        &["chat", "list", "--help"][..],
        &["chat", "info", "--help"][..],
        &["chat", "members", "--help"][..],
        &["media", "--help"][..],
        &["forward", "--help"][..],
        &["provider", "scopes", "--help"][..],
    ] {
        handle_im_command(&host, port, &s(help_args)).unwrap();
    }
    handle_im_command(&host, port, &s(&["history"])).unwrap();
    handle_im_command(&host, port, &s(&["provider"])).unwrap();
}

#[tokio::test]
async fn im_ops_cli_argument_validation_and_provider_resolution_edges() {
    let empty_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/providers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&empty_server)
        .await;
    let (ehost, eport) = mock_host_port(&empty_server);
    assert!(handle_im_command(&ehost, eport, &s(&["chat", "list"])).is_err());

    let multi_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/providers"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"id": "f1", "provider_type": "feishu", "enabled": true},
            {"id": "f2", "provider_type": "feishu", "enabled": true}
        ])))
        .mount(&multi_server)
        .await;
    let (mhost, mport) = mock_host_port(&multi_server);
    let err = handle_im_command(&mhost, mport, &s(&["chat", "list"])).unwrap_err();
    assert!(err.to_string().contains("multiple enabled Feishu"));

    let server = MockServer::start().await;
    mount_single_feishu_provider(&server).await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/messages/om_empty/reactions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/pins"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/chats"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/_bifrost/api/im-gateway/chats/oc_empty/members"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": []})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/_bifrost/api/im-gateway/providers/feishu-main/messages",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {
                "id": "m1",
                "direction": "outbound",
                "status": "recalled",
                "target_name": "Ops",
                "content_preview": "recalled msg",
                "timestamp": 1700000000000i64
            }
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/_bifrost/api/im-gateway/messages/om_err/resources/fk_err",
        ))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "not found"})))
        .mount(&server)
        .await;

    let (host, port) = mock_host_port(&server);
    handle_im_command(
        &host,
        port,
        &s(&[
            "reaction",
            "list",
            "om_empty",
            "--page-size",
            "10",
            "--page-token",
            "pt1",
            "--provider",
            "feishu-main",
        ]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "pin",
            "list",
            "--chat-id",
            "oc_1",
            "--page-size",
            "10",
            "--page-token",
            "pt1",
            "--provider",
            "feishu-main",
        ]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "chat",
            "list",
            "--page-size",
            "10",
            "--page-token",
            "pt1",
            "--provider",
            "feishu-main",
        ]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&[
            "chat",
            "members",
            "oc_empty",
            "--limit",
            "50",
            "--page-token",
            "pt1",
            "--provider",
            "feishu-main",
        ]),
    )
    .unwrap();
    handle_im_command(
        &host,
        port,
        &s(&["messages", "list", "--provider", "feishu-main"]),
    )
    .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let out_err = temp.path().join("err.bin");
    assert!(handle_im_command(
        &host,
        port,
        &s(&[
            "media",
            "download",
            "om_err",
            "--file-key",
            "fk_err",
            "--type",
            "file",
            "--out",
            out_err.to_str().unwrap(),
            "--format",
            "json",
        ])
    )
    .is_err());

    for invalid_args in [
        &["recall", "om_1", "extra"][..],
        &["recall", "om_1", "--format", "xml"][..],
        &["edit", "om_1", "extra", "--text", "a"][..],
        &["edit", "om_1", "--unknown"][..],
        &["edit", "--text", "a"][..],
        &["edit", "om_1", "--post-file", "/nonexistent/file.md"][..],
        &["edit", "om_1", "--card-file", "/nonexistent/card.json"][..],
        &["reaction"][..],
        &["reaction", "add", "om_1"][..],
        &["reaction", "add", "om_1", "extra", "--emoji", "OK"][..],
        &["reaction", "add", "om_1", "--unknown"][..],
        &["reaction", "list"][..],
        &["reaction", "list", "om_1", "--page-size", "abc"][..],
        &["reaction", "list", "om_1", "--unknown"][..],
        &["reaction", "list", "om_1", "extra"][..],
        &["reaction", "delete"][..],
        &["reaction", "delete", "om_1"][..],
        &["reaction", "delete", "om_1", "--unknown"][..],
        &["reaction", "delete", "om_1", "extra"][..],
        &["read"][..],
        &["read", "om_1", "extra"][..],
        &["read", "om_1", "--unknown"][..],
        &["read", "om_1", "--no-expand-forward", "--format", "bad"][..],
        &["media"][..],
        &["media", "download"][..],
        &["media", "download", "om_1"][..],
        &["media", "download", "om_1", "--file-key", "k"][..],
        &[
            "media",
            "download",
            "om_1",
            "--file-key",
            "k",
            "--type",
            "video",
            "--out",
            "/tmp/x", // windows-pitfall-ok: invalid --type parser fixture, no filesystem I/O
        ][..],
        &[
            "media",
            "download",
            "om_1",
            "--file-key",
            "k",
            "--type",
            "image",
        ][..],
        &["media", "download", "om_1", "extra"][..],
        &["media", "download", "om_1", "--unknown"][..],
        &["forward", "--merge", "--thread", "t1", "--owner"][..],
        &["forward", "--thread", "t1", "om_1", "--owner"][..],
        &["forward", "--merge", "--owner"][..],
        &["forward", "om_1", "--receive-id-type", "open_id"][..],
        &["forward", "om_1", "--owner", "--chat-id", "oc_1"][..],
        &["forward", "om_1", "--unknown", "--owner"][..],
        &["history", "messages"][..],
        &["history", "messages", "--chat-id", "oc_1", "--limit", "abc"][..],
        &["history", "messages", "--chat-id", "oc_1", "--limit", "0"][..],
        &["history", "messages", "--chat-id", "oc_1", "--sort", "bad"][..],
        &["history", "messages", "--chat-id", "oc_1", "--unknown"][..],
        &["pin"][..],
        &["pin", "add"][..],
        &["pin", "add", "om_1", "extra"][..],
        &["pin", "add", "om_1", "--unknown"][..],
        &["pin", "delete"][..],
        &["pin", "delete", "om_1", "extra"][..],
        &["pin", "delete", "om_1", "--unknown"][..],
        &["pin", "list"][..],
        &["pin", "list", "--chat-id", "oc_1", "--page-size", "abc"][..],
        &["pin", "list", "--chat-id", "oc_1", "--unknown"][..],
        &["chat"][..],
        &["chat", "list", "--page-size", "abc"][..],
        &["chat", "list", "--unknown"][..],
        &["chat", "info"][..],
        &["chat", "info", "oc_1", "extra"][..],
        &["chat", "info", "oc_1", "--unknown"][..],
        &["chat", "members"][..],
        &["chat", "members", "oc_1", "--limit", "abc"][..],
        &["chat", "members", "oc_1", "extra"][..],
        &["chat", "members", "oc_1", "--unknown"][..],
        &["provider", "scopes", "feishu-main", "extra"][..],
        &["provider", "scopes", "feishu-main", "--unknown"][..],
    ] {
        assert!(
            handle_im_command(&host, port, &s(invalid_args)).is_err(),
            "expected error for {invalid_args:?}"
        );
    }
}
