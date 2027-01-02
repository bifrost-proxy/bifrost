use super::*;

async fn spawn_new_group_feishu_server() -> (
    String,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake Feishu server");
    let address = listener.local_addr().expect("fake Feishu address");
    let creates = Arc::new(AtomicUsize::new(0));
    let server_creates = Arc::clone(&creates);
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let creates = Arc::clone(&server_creates);
            tokio::spawn(async move {
                let handler = service_fn(move |request: Request<Incoming>| {
                    let creates = Arc::clone(&creates);
                    async move {
                        let path = request.uri().path();
                        let body = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                            r#"{"code":0,"tenant_access_token":"token","expire":7200}"#
                        } else if path.ends_with("/im/v1/chats") {
                            creates.fetch_add(1, Ordering::SeqCst);
                            r#"{"code":0,"data":{"chat_id":"oc_created","name":"发布群"}}"#
                        } else {
                            r#"{"code":0,"data":{"message_id":"om_reply"}}"#
                        };
                        Ok::<_, std::convert::Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .body(Full::new(Bytes::from_static(body.as_bytes())))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });
    (format!("http://{address}/open-apis"), creates, task)
}

async fn spawn_new_group_feishu_response_server(
    create_body: &'static str,
    message_body: &'static str,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake Feishu response server");
    let address = listener.local_addr().expect("fake Feishu address");
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let handler = service_fn(move |request: Request<Incoming>| async move {
                    let path = request.uri().path();
                    let body = if path.ends_with("/auth/v3/tenant_access_token/internal") {
                        r#"{"code":0,"tenant_access_token":"token","expire":7200}"#
                    } else if path.ends_with("/im/v1/chats") {
                        create_body
                    } else {
                        message_body
                    };
                    Ok::<_, std::convert::Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from_static(body.as_bytes())))
                            .unwrap(),
                    )
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });
    (format!("http://{address}/open-apis"), task)
}

fn new_group_event(
    provider: &ImProviderConfig,
    user_id: Option<&str>,
    message_id: &str,
) -> ImEvent {
    ImEvent {
        event_id: format!("event-{message_id}"),
        provider_id: provider.id.clone(),
        provider_type: provider.provider_type,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("oc_source".to_string()),
            user_id: user_id.map(str::to_string),
            message_id: Some(message_id.to_string()),
            ..Default::default()
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: "/new 发布群".to_string(),
            ..Default::default()
        }),
        received_at: now_ms(),
        raw_digest: None,
    }
}

#[tokio::test]
pub(super) async fn im_new_group_handler_enforces_owner_and_persists_success_for_replay() {
    use std::sync::atomic::Ordering;
    let temp = tempfile::tempdir().expect("temp data dir");
    let service = ImGatewayService::new(temp.path());
    let (base_url, creates, server) = spawn_new_group_feishu_server().await;
    let mut provider = test_provider();
    provider.owner_open_id = Some("ou_owner".to_string());
    provider.base_url = Some(base_url);
    provider.secret_ref = Some("secret".to_string());
    let client =
        ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
    let owner_event = new_group_event(&provider, Some("ou_owner"), "om-new");

    assert!(
        handle_im_new_group_command(
            "/new 发布群",
            &client,
            &provider,
            &owner_event,
            &service.group_context_store,
            &service.message_log_store,
        )
        .await
    );
    assert!(
        handle_im_new_group_command(
            "/new 发布群",
            &client,
            &provider,
            &owner_event,
            &service.group_context_store,
            &service.message_log_store,
        )
        .await
    );
    assert_eq!(creates.load(Ordering::SeqCst), 1);
    assert!(service.message_log_store.list().iter().any(|log| log
        .content
        .as_deref()
        .is_some_and(|text| text.contains("未重复创建"))));

    let denied = new_group_event(&provider, Some("ou_other"), "om-denied");
    assert!(
        handle_im_new_group_command(
            "/new 越权群",
            &client,
            &provider,
            &denied,
            &service.group_context_store,
            &service.message_log_store,
        )
        .await
    );
    let missing_sender = new_group_event(&provider, None, "om-missing-sender");
    assert!(
        handle_im_new_group_command(
            "/new 缺发送者",
            &client,
            &provider,
            &missing_sender,
            &service.group_context_store,
            &service.message_log_store,
        )
        .await
    );
    let mut no_owner = provider.clone();
    no_owner.owner_open_id = None;
    assert!(
        handle_im_new_group_command(
            "/new 无 owner",
            &client,
            &no_owner,
            &owner_event,
            &service.group_context_store,
            &service.message_log_store,
        )
        .await
    );
    assert!(
        handle_im_new_group_command(
            "/new",
            &client,
            &provider,
            &owner_event,
            &service.group_context_store,
            &service.message_log_store,
        )
        .await
    );
    let mut weixin = provider.clone();
    weixin.provider_type = ImProviderType::Weixin;
    assert!(
        !handle_im_new_group_command(
            "/new ignored",
            &client,
            &weixin,
            &owner_event,
            &service.group_context_store,
            &service.message_log_store,
        )
        .await
    );
    server.abort();
}

#[tokio::test]
pub(super) async fn im_new_group_handler_reports_storage_api_and_welcome_failures() {
    async fn run_case(
        create_body: &'static str,
        message_body: &'static str,
        mutate_store: impl FnOnce(&ImGroupContextStore),
        expected: &str,
        blank_message_id: bool,
    ) {
        let temp = tempfile::tempdir().expect("temp data dir");
        let service = ImGatewayService::new(temp.path());
        mutate_store(&service.group_context_store);
        let (base_url, server) =
            spawn_new_group_feishu_response_server(create_body, message_body).await;
        let mut provider = test_provider();
        provider.owner_open_id = Some("ou_owner".to_string());
        provider.base_url = Some(base_url);
        provider.secret_ref = Some("secret".to_string());
        let client =
            ImProviderClient::Feishu(Arc::new(crate::im_gateway::feishu::FeishuProvider::new()));
        let mut event = new_group_event(&provider, Some("ou_owner"), "om-error");
        if blank_message_id {
            event.source.message_id = Some(" ".to_string());
        }

        assert!(
            handle_im_new_group_command(
                "/new 失败路径群",
                &client,
                &provider,
                &event,
                &service.group_context_store,
                &service.message_log_store,
            )
            .await
        );
        assert!(
            service.message_log_store.list().iter().any(|log| log
                .content
                .as_deref()
                .is_some_and(|text| text.contains(expected))),
            "missing expected reply fragment: {expected}"
        );
        server.abort();
    }

    run_case(
        r#"{"code":0,"data":{"chat_id":"oc_created","name":"失败路径群"}}"#,
        r#"{"code":0,"data":{"message_id":"om_reply"}}"#,
        |store| {
            let connection = rusqlite::Connection::open(store.file_path()).unwrap();
            connection
                .execute("DROP TABLE im_feishu_new_groups", [])
                .unwrap();
        },
        "读取建群幂等记录失败",
        false,
    )
    .await;

    run_case(
        r#"{"code":999,"msg":"forbidden"}"#,
        r#"{"code":0,"data":{"message_id":"om_reply"}}"#,
        |_| {},
        "创建飞书群失败",
        true,
    )
    .await;

    run_case(
        r#"{"code":0,"data":{"chat_id":"oc_created","name":"失败路径群"}}"#,
        r#"{"code":0,"data":{"message_id":"om_reply"}}"#,
        |store| {
            let connection = rusqlite::Connection::open(store.file_path()).unwrap();
            connection
                .execute_batch(
                    "CREATE TRIGGER reject_new_group_insert
                     BEFORE INSERT ON im_feishu_new_groups
                     BEGIN SELECT RAISE(ABORT, 'reject insert'); END;",
                )
                .unwrap();
        },
        "保存幂等记录失败",
        false,
    )
    .await;

    run_case(
        r#"{"code":0,"data":{"chat_id":"oc_created","name":"失败路径群"}}"#,
        r#"{"code":999,"msg":"send denied"}"#,
        |_| {},
        "欢迎消息发送失败",
        false,
    )
    .await;

    let weixin = ImProviderClient::Weixin(Arc::new(WeixinProvider::new()));
    let error = weixin
        .create_feishu_group_chat(&test_provider(), "群", "ou_owner", "uuid")
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("only supported by Feishu"));
}

#[test]
pub(super) fn provider_agent_config_patch_sets_and_clears_overrides() {
    let mut provider = test_provider();

    apply_provider_patch(
        &mut provider,
        &serde_json::json!({
            "agent_config": {
                "runner": "codex",
                "work_dir": " /tmp/bifrost-im ",
                "base_instructions": " Provider prompt "
            }
        }),
    );

    let agent_config = provider.agent_config.as_ref().expect("agent_config");
    assert_eq!(
        agent_config.runner,
        Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()))
    );
    assert_eq!(agent_config.work_dir.as_deref(), Some("/tmp/bifrost-im"));
    assert_eq!(
        agent_config.base_instructions.as_deref(),
        Some("Provider prompt")
    );

    apply_provider_patch(
        &mut provider,
        &serde_json::json!({
            "agent_config": {
                "runner": null,
                "work_dir": null,
                "base_instructions": ""
            }
        }),
    );

    assert!(provider.agent_config.is_none());
}

#[test]
pub(super) fn provider_create_payload_maps_app_secret_without_exposing_it() {
    let provider = parse_provider_create_payload(serde_json::json!({
        "id": "feishu-main",
        "provider_type": "feishu",
        "display_name": "Feishu Main",
        "enabled": true,
        "app_id": "cli_xxx",
        "app_secret": "sk_test_secret",
        "event_connection_enabled": true,
        "event_types": []
    }))
    .expect("provider create payload should parse");

    assert_eq!(provider.secret_ref.as_deref(), Some("sk_test_secret"));
    assert_eq!(provider.display_name, "Feishu Main");

    let safe = sanitize_provider(&provider);
    assert_eq!(
        safe.get("secret_configured").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert!(safe.get("secret_ref").is_none());
    assert!(safe.get("app_secret").is_none());
    assert!(!safe.to_string().contains("sk_test_secret"));
}

#[test]
pub(super) fn provider_create_payload_defaults_missing_display_name_to_id() {
    let provider = parse_provider_create_payload(serde_json::json!({
        "id": "feishu-main",
        "provider_type": "feishu",
        "enabled": true,
        "app_id": "cli_xxx",
        "app_secret": "sk_test_secret",
        "event_connection_enabled": true,
        "event_types": []
    }))
    .expect("provider create payload should default display_name");

    assert_eq!(provider.display_name, "feishu-main");
    assert_eq!(provider.secret_ref.as_deref(), Some("sk_test_secret"));
}

#[test]
pub(super) fn provider_create_payload_forces_feishu_base_url() {
    let provider = parse_provider_create_payload(serde_json::json!({
        "id": "feishu-main",
        "provider_type": "feishu",
        "display_name": "Feishu Main",
        "enabled": true,
        "app_id": "cli_xxx",
        "app_secret": "sk_test_secret",
        "base_url": "https://evil.example/open-apis",
        "event_connection_enabled": true,
        "event_types": []
    }))
    .expect("provider create payload should parse");

    assert_eq!(
        provider.base_url.as_deref(),
        Some("https://open.feishu.cn/open-apis")
    );
}

#[test]
pub(super) fn feishu_setup_pending_sessions_survive_service_restart() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let service = ImGatewayService::new(temp_dir.path());
    service.feishu_setup_pending.write().insert(
        "fas_restore".to_string(),
        PendingFeishuSetup {
            device_code: "device-code".to_string(),
            interval_seconds: 5,
            expires_at_ms: now_ms() + 60_000,
            app_id: Some("cli_restored".to_string()),
            app_secret: Some("secret".to_string()),
            owner_open_id: Some("ou_owner".to_string()),
            brand: FeishuSetupBrand::Feishu,
            provider_payload: Some(serde_json::json!({
                "id": "feishu-main",
                "provider_type": "feishu",
                "display_name": "Feishu Main",
                "enabled": true,
                "event_connection_enabled": true,
                "event_types": ["message.receive"],
                "agent_config": {
                    "runner": "traex"
                }
            })),
            created_provider_id: None,
            auto_connect: false,
        },
    );
    save_pending_feishu_setups(&service);

    let restored = ImGatewayService::new(temp_dir.path());
    let pending = restored
        .feishu_setup_pending
        .read()
        .get("fas_restore")
        .cloned()
        .expect("pending setup should be restored");

    assert_eq!(pending.device_code, "device-code");
    assert_eq!(pending.app_id.as_deref(), Some("cli_restored"));
    assert_eq!(pending.app_secret.as_deref(), Some("secret"));
    assert_eq!(pending.owner_open_id.as_deref(), Some("ou_owner"));
    assert_eq!(pending.brand, FeishuSetupBrand::Feishu);
    assert!(pending.provider_payload.is_some());
    assert!(pending.created_provider_id.is_none());
}

#[tokio::test]
pub(super) async fn feishu_setup_confirmed_session_creates_provider_from_draft() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let service = ImGatewayService::new(temp_dir.path());
    service.feishu_setup_pending.write().insert(
        "fas_confirmed".to_string(),
        PendingFeishuSetup {
            device_code: "device-code".to_string(),
            interval_seconds: 5,
            expires_at_ms: now_ms() + 60_000,
            app_id: Some("cli_confirmed".to_string()),
            app_secret: Some("secret".to_string()),
            owner_open_id: Some("ou_owner".to_string()),
            brand: FeishuSetupBrand::Feishu,
            provider_payload: Some(serde_json::json!({
                "id": "feishu-main",
                "provider_type": "feishu",
                "display_name": "Feishu Main",
                "enabled": false,
                "owner_open_id": "ou_stale_draft_owner",
                "base_url": "https://evil.example/open-apis",
                "event_connection_enabled": false,
                "event_types": [],
                "agent_config": {
                    "runner": "traex"
                }
            })),
            created_provider_id: None,
            auto_connect: false,
        },
    );

    poll_and_complete_feishu_setup_session(&service, "fas_confirmed")
        .await
        .expect("confirmed setup should create provider from draft");

    let provider = service
        .provider_store
        .get("feishu-main")
        .expect("provider should be created");
    assert_eq!(provider.app_id.as_deref(), Some("cli_confirmed"));
    assert_eq!(provider.secret_ref.as_deref(), Some("secret"));
    assert_eq!(provider.owner_open_id.as_deref(), Some("ou_owner"));
    assert!(provider.enabled);
    assert!(provider.event_connection_enabled);
    assert_eq!(provider.event_types, vec!["message.receive"]);
    assert_eq!(
        provider.base_url.as_deref(),
        Some("https://open.feishu.cn/open-apis")
    );
    assert_eq!(
        provider
            .agent_config
            .as_ref()
            .and_then(|config| config.runner.as_ref()),
        Some(&bifrost_agent::AgentRunnerMode::Custom("traex".to_string()))
    );

    let pending = service
        .feishu_setup_pending
        .read()
        .get("fas_confirmed")
        .cloned()
        .expect("pending setup remains available for CLI status");
    assert_eq!(pending.created_provider_id.as_deref(), Some("feishu-main"));
}

#[test]
pub(super) fn provider_create_payload_preserves_lark_fixed_base_url() {
    let provider = parse_provider_create_payload(serde_json::json!({
        "id": "lark-main",
        "provider_type": "feishu",
        "display_name": "Lark Main",
        "enabled": true,
        "app_id": "cli_xxx",
        "app_secret": "sk_test_secret",
        "base_url": "https://open.larksuite.com",
        "event_connection_enabled": true,
        "event_types": []
    }))
    .expect("provider create payload should parse");

    assert_eq!(
        provider.base_url.as_deref(),
        Some("https://open.larksuite.com/open-apis")
    );
}

#[test]
pub(super) fn provider_patch_forces_feishu_base_url() {
    let mut provider = parse_provider_create_payload(serde_json::json!({
        "id": "feishu-main",
        "provider_type": "feishu",
        "display_name": "Feishu Main",
        "enabled": true,
        "app_id": "cli_xxx",
        "app_secret": "sk_test_secret",
        "base_url": "https://open.feishu.cn/open-apis",
        "event_connection_enabled": true,
        "event_types": []
    }))
    .expect("provider create payload should parse");

    apply_provider_patch(
        &mut provider,
        &serde_json::json!({
            "base_url": "https://evil.example/open-apis"
        }),
    );

    assert_eq!(
        provider.base_url.as_deref(),
        Some("https://open.feishu.cn/open-apis")
    );
}

#[test]
pub(super) fn provider_security_mode_create_patch_validate_and_sanitize() {
    use crate::im_gateway::types::ImProviderSecurityMode;

    assert_eq!(
        ImProviderSecurityMode::parse("owner_manager"),
        Some(ImProviderSecurityMode::OwnerManager)
    );
    assert_eq!(
        ImProviderSecurityMode::parse("owner-manager"),
        Some(ImProviderSecurityMode::OwnerManager)
    );
    assert_eq!(
        ImProviderSecurityMode::parse("strict_application"),
        Some(ImProviderSecurityMode::StrictApplication)
    );
    assert_eq!(
        ImProviderSecurityMode::parse("STRICT-APPLICATION"),
        Some(ImProviderSecurityMode::StrictApplication)
    );
    assert_eq!(ImProviderSecurityMode::parse("invalid"), None);
    assert_eq!(
        ImProviderSecurityMode::OwnerManager.as_str(),
        "owner_manager"
    );
    assert_eq!(
        ImProviderSecurityMode::StrictApplication.as_str(),
        "strict_application"
    );

    // Creating a provider with ONLY agent_config.security_mode must survive normalization
    let mut created = parse_provider_create_payload(serde_json::json!({
        "id": "feishu-strict",
        "provider_type": "feishu",
        "display_name": "Feishu Strict",
        "enabled": true,
        "app_id": "cli_strict",
        "app_secret": "sk_strict",
        "event_connection_enabled": true,
        "event_types": ["message.receive"],
        "agent_config": {
            "security_mode": "strict_application"
        }
    }))
    .expect("strict provider create payload should parse");
    normalize_provider_agent_config(&mut created);
    assert_eq!(
        created.effective_security_mode(),
        ImProviderSecurityMode::StrictApplication
    );
    assert!(created.is_strict_application_mode());
    let sanitized = sanitize_provider(&created);
    assert_eq!(
        sanitized["agent_config"]["security_mode"],
        serde_json::json!("strict_application")
    );

    // Invalid security_mode values are rejected by validate_provider_patch
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "security_mode": "bogus" }
    }))
    .is_err());
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "security_mode": 42 }
    }))
    .is_err());
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "mode": "bogus" }
    }))
    .is_err());
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "mode": 123 }
    }))
    .is_err());

    // Valid PATCH transitions: strict_application -> owner_manager -> null (default owner_manager)
    let to_owner = serde_json::json!({
        "agent_config": { "security_mode": "owner_manager" }
    });
    assert!(validate_provider_patch(&to_owner).is_ok());
    apply_provider_patch(&mut created, &to_owner);
    assert_eq!(
        created.effective_security_mode(),
        ImProviderSecurityMode::OwnerManager
    );
    assert!(!created.is_strict_application_mode());
    assert_eq!(
        sanitize_provider(&created)["agent_config"]["security_mode"],
        serde_json::json!("owner_manager")
    );

    let to_strict_hyphen = serde_json::json!({
        "agent_config": { "security_mode": "strict-application" }
    });
    assert!(validate_provider_patch(&to_strict_hyphen).is_ok());
    apply_provider_patch(&mut created, &to_strict_hyphen);
    assert_eq!(
        created.effective_security_mode(),
        ImProviderSecurityMode::StrictApplication
    );

    let reset_null = serde_json::json!({
        "agent_config": { "security_mode": null }
    });
    assert!(validate_provider_patch(&reset_null).is_ok());
    apply_provider_patch(&mut created, &reset_null);
    assert_eq!(
        created.effective_security_mode(),
        ImProviderSecurityMode::OwnerManager
    );
    assert!(created.agent_config.is_none());
}

#[tokio::test]
pub(super) async fn provider_http_create_get_and_patch_security_mode_roundtrip() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let service = Arc::new(ImGatewayService::new(temp_dir.path()));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
    let addr = listener.local_addr().expect("local addr");
    let svc = Arc::clone(&service);
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let svc = Arc::clone(&svc);
            tokio::spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let svc = Arc::clone(&svc);
                    async move {
                        let path = req.uri().path().to_string();
                        Ok::<_, hyper::Error>(handle_im_gateway(req, Some(svc), &path).await)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/im-gateway/providers");

    // 1. POST /providers with security_mode = strict_application
    let create_resp = client
        .post(&base)
        .json(&serde_json::json!({
            "id": "feishu-sec-http",
            "provider_type": "feishu",
            "display_name": "Feishu Sec",
            "enabled": true,
            "app_id": "cli_sec",
            "app_secret": "sk_sec",
            "owner_open_id": "ou_owner",
            "event_connection_enabled": true,
            "event_types": ["message.receive"],
            "agent_config": { "security_mode": "strict_application" }
        }))
        .send()
        .await
        .expect("create provider");
    assert_eq!(create_resp.status(), reqwest::StatusCode::OK);

    // 2. GET /providers/feishu-sec-http returns strict_application
    let fetched: serde_json::Value = client
        .get(format!("{base}/feishu-sec-http"))
        .send()
        .await
        .expect("get provider")
        .json()
        .await
        .expect("json");
    assert_eq!(
        fetched["agent_config"]["security_mode"],
        serde_json::json!("strict_application")
    );

    // 3. PATCH invalid security_mode -> 400
    let invalid_resp = client
        .patch(format!("{base}/feishu-sec-http"))
        .json(&serde_json::json!({
            "agent_config": { "security_mode": "unknown_mode" }
        }))
        .send()
        .await
        .expect("invalid patch");
    assert_eq!(invalid_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // 4. PATCH valid owner_manager -> 200 and persisted
    let patch_resp = client
        .patch(format!("{base}/feishu-sec-http"))
        .json(&serde_json::json!({
            "agent_config": { "security_mode": "owner_manager" }
        }))
        .send()
        .await
        .expect("valid patch");
    assert_eq!(patch_resp.status(), reqwest::StatusCode::OK);

    let updated: serde_json::Value = client
        .get(format!("{base}/feishu-sec-http"))
        .send()
        .await
        .expect("get updated provider")
        .json()
        .await
        .expect("json");
    assert_eq!(
        updated["agent_config"]["security_mode"],
        serde_json::json!("owner_manager")
    );

    server.abort();
}

#[test]
pub(super) fn provider_workspace_scoped_mode_and_allowed_paths_validation() {
    use crate::im_gateway::types::{
        normalize_workspace_allowed_paths, validate_workspace_allowed_path, ImProviderSecurityMode,
    };

    let base_tmp = std::env::temp_dir();
    let repo_a = base_tmp.join("bifrost-repo-a").display().to_string();
    let repo_a_trailing = format!("{repo_a}/");
    let repo_b = base_tmp.join("bifrost-repo-b").display().to_string();
    let repo_c = base_tmp.join("bifrost-repo-c").display().to_string();
    let traversal_a = base_tmp
        .join("safe")
        .join("..")
        .join("escape")
        .display()
        .to_string();

    assert_eq!(
        ImProviderSecurityMode::parse("workspace_scoped"),
        Some(ImProviderSecurityMode::WorkspaceScoped)
    );
    assert_eq!(
        ImProviderSecurityMode::parse("WORKSPACE-SCOPED"),
        Some(ImProviderSecurityMode::WorkspaceScoped)
    );
    assert_eq!(
        ImProviderSecurityMode::WorkspaceScoped.as_str(),
        "workspace_scoped"
    );

    assert_eq!(
        validate_workspace_allowed_path(&format!(" {repo_a_trailing} ")).unwrap(),
        repo_a
    );
    assert!(validate_workspace_allowed_path("").is_err());
    assert!(validate_workspace_allowed_path("relative/repo").is_err());
    assert!(validate_workspace_allowed_path(&traversal_a).is_err());

    let deduped = normalize_workspace_allowed_paths(&[
        "  ".to_string(),
        repo_a_trailing.clone(),
        repo_b.clone(),
        repo_a.clone(),
    ])
    .expect("valid paths")
    .expect("non-empty paths");
    assert_eq!(deduped, vec![repo_a.clone(), repo_b.clone()]);
    assert_eq!(
        normalize_workspace_allowed_paths(&["  ".to_string()]).unwrap(),
        None
    );
    assert!(normalize_workspace_allowed_paths(&["relative/dir".to_string()]).is_err());

    // Create with workspace_scoped + workspace_allowed_paths survives normalization
    let mut provider = parse_provider_create_payload(serde_json::json!({
        "id": "feishu-ws-scoped",
        "provider_type": "feishu",
        "display_name": "Feishu Workspace Scoped",
        "enabled": true,
        "app_id": "cli_ws",
        "app_secret": "sk_ws",
        "event_connection_enabled": true,
        "event_types": ["message.receive"],
        "agent_config": {
            "security_mode": "workspace_scoped",
            "workspace_allowed_paths": [repo_a_trailing, repo_b, repo_a]
        }
    }))
    .expect("parse workspace_scoped provider");
    normalize_provider_agent_config(&mut provider);
    assert!(provider.is_workspace_scoped_mode());
    assert!(!provider.is_strict_application_mode());
    assert_eq!(
        provider.effective_workspace_allowed_paths(),
        vec![repo_a, repo_b]
    );

    // PATCH validation rejects invalid paths & non-array values
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "workspace_allowed_paths": "not-an-array" }
    }))
    .is_err());
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "workspace_allowed_paths": [123] }
    }))
    .is_err());
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "workspace_allowed_paths": ["relative/path"] }
    }))
    .is_err());
    assert!(validate_provider_patch(&serde_json::json!({
        "agent_config": { "workspace_allowed_paths": [traversal_a] }
    }))
    .is_err());

    // PATCH empty array or null resets workspace_allowed_paths to None
    let clear_empty = serde_json::json!({
        "agent_config": { "workspace_allowed_paths": [] }
    });
    assert!(validate_provider_patch(&clear_empty).is_ok());
    apply_provider_patch(&mut provider, &clear_empty);
    assert!(provider.effective_workspace_allowed_paths().is_empty());
    assert!(provider
        .agent_config
        .as_ref()
        .unwrap()
        .workspace_allowed_paths
        .is_none());

    let set_one = serde_json::json!({
        "agent_config": { "workspace_allowed_paths": [repo_c] }
    });
    assert!(validate_provider_patch(&set_one).is_ok());
    apply_provider_patch(&mut provider, &set_one);
    assert_eq!(provider.effective_workspace_allowed_paths(), vec![repo_c]);

    let clear_null = serde_json::json!({
        "agent_config": { "workspace_allowed_paths": null }
    });
    assert!(validate_provider_patch(&clear_null).is_ok());
    apply_provider_patch(&mut provider, &clear_null);
    assert!(provider.effective_workspace_allowed_paths().is_empty());
}

#[test]
pub(super) fn workspace_scoped_sandbox_tightens_owner_turn_and_preserves_non_owner_readonly() {
    use crate::im_gateway::external_cli::{ExternalCliAdapterConfig, ExternalCliRunRequest};
    use crate::im_gateway::types::ImProviderSecurityMode;

    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let allowed_a = std::env::temp_dir()
        .join("bifrost-allowed-a")
        .display()
        .to_string();
    let allowed_b = std::env::temp_dir()
        .join("bifrost-allowed-b")
        .display()
        .to_string();
    let service = ImGatewayService::new(temp_dir.path());

    let mut provider = test_provider();
    provider.id = "feishu-ws-sandbox".to_string();
    provider.owner_open_id = Some("ou_owner".to_string());
    provider.owner_auth_enabled = true;
    provider.agent_config = Some(ImProviderAgentConfig {
        mode: Some(crate::im_gateway::types::ImProviderAgentMode::Manager),
        security_mode: Some(ImProviderSecurityMode::WorkspaceScoped),
        workspace_allowed_paths: Some(vec![allowed_a.clone(), allowed_b.clone()]),
        ..Default::default()
    });
    service.provider_store.add(provider.clone()).unwrap();

    let make_request = |session_key: &str| ExternalCliRunRequest {
        images: Vec::new(),
        files: Vec::new(),
        message: "check workspace".to_string(),
        operation: "ask".to_string(),
        params: serde_json::Value::Null,
        provider_id: Some(provider.id.clone()),
        runner_id: Some("Codex".to_string()),
        session_key: Some(session_key.to_string()),
        runtime: "external_cli".to_string(),
        adapter: "codex".to_string(),
        work_dir: Some(temp_dir.path().to_path_buf()),
        instructions: None,
        adapter_config: ExternalCliAdapterConfig {
            danger_full_access: Some(true),
            add_dirs: vec![allowed_a.clone()],
            ..Default::default()
        },
        allow_work_dirs: vec![temp_dir.path().display().to_string()],
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };

    // 1. Owner normal turn under workspace_scoped -> tightened to workspace-write + add_dirs merged & deduped
    let mut owner_req = make_request("feishu-ws-sandbox:ou_owner");
    manager::apply_workspace_scoped_sandbox(&provider, &mut owner_req);
    assert_eq!(
        owner_req.adapter_config.sandbox.as_deref(),
        Some("workspace-write")
    );
    assert_eq!(owner_req.adapter_config.danger_full_access, Some(false));
    assert_eq!(
        owner_req.adapter_config.add_dirs,
        vec![allowed_a.clone(), allowed_b.clone()]
    );
    assert!(owner_req.allow_work_dirs.iter().any(|d| d == &allowed_b));

    // 2. Already read-only request (e.g. non-owner turn) must NEVER be loosened to workspace-write
    let mut readonly_req = make_request("feishu-ws-sandbox:group:oc_1");
    readonly_req.adapter_config.sandbox = Some("read-only".to_string());
    manager::apply_workspace_scoped_sandbox(&provider, &mut readonly_req);
    assert_eq!(
        readonly_req.adapter_config.sandbox.as_deref(),
        Some("read-only")
    );
    assert_eq!(readonly_req.adapter_config.danger_full_access, Some(false));

    // 3. owner_manager mode remains untouched
    let mut owner_mgr = provider.clone();
    owner_mgr.agent_config.as_mut().unwrap().security_mode =
        Some(ImProviderSecurityMode::OwnerManager);
    let mut full_req = make_request("feishu-ws-sandbox:ou_owner");
    manager::apply_workspace_scoped_sandbox(&owner_mgr, &mut full_req);
    assert_eq!(full_req.adapter_config.danger_full_access, Some(true));
    assert_eq!(full_req.adapter_config.sandbox, None);
    assert_eq!(full_req.adapter_config.add_dirs, vec![allowed_a]);
}

#[tokio::test]
pub(super) async fn workspace_scoped_worker_spawn_enforces_workspace_and_allowlist_boundaries() {
    use crate::im_gateway::types::ImProviderSecurityMode;

    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let allowed_dir = tempfile::tempdir().expect("allowed external dir");
    let allowed_subdir = allowed_dir.path().join("subproject");
    std::fs::create_dir_all(&allowed_subdir).expect("create allowed subdir");
    let forbidden_dir = tempfile::tempdir().expect("forbidden external dir");

    let service = Arc::new(ImGatewayService::new(temp_dir.path()));
    let mut provider = test_provider();
    provider.id = "feishu-ws-spawn".to_string();
    provider.owner_open_id = Some("ou_owner".to_string());
    provider.agent_config = Some(ImProviderAgentConfig {
        mode: Some(crate::im_gateway::types::ImProviderAgentMode::Manager),
        security_mode: Some(ImProviderSecurityMode::WorkspaceScoped),
        workspace_allowed_paths: Some(vec![allowed_dir.path().display().to_string()]),
        ..Default::default()
    });
    service.provider_store.add(provider.clone()).unwrap();

    // Ensure Manager workspace + worktrees subdir exist
    let ws_root = crate::im_gateway::ensure_manager_workspace(temp_dir.path(), &provider)
        .expect("ensure manager workspace");
    let wt_subdir = ws_root.join("worktrees").join("wt_demo");
    std::fs::create_dir_all(&wt_subdir).expect("create worktree subdir");

    // Unit validation checks
    assert!(
        manager::validate_workspace_scoped_worker_cwd(temp_dir.path(), &provider, &ws_root).is_ok()
    );
    assert!(
        manager::validate_workspace_scoped_worker_cwd(temp_dir.path(), &provider, &wt_subdir)
            .is_ok()
    );
    assert!(manager::validate_workspace_scoped_worker_cwd(
        temp_dir.path(),
        &provider,
        &allowed_subdir
    )
    .is_ok());
    let err = manager::validate_workspace_scoped_worker_cwd(
        temp_dir.path(),
        &provider,
        forbidden_dir.path(),
    )
    .expect_err("forbidden dir must be blocked");
    assert!(err.contains("workspace_scoped"));
    assert!(err.contains("--workspace-allowed-path"));

    // HTTP spawn endpoint returns 403 Forbidden for out-of-scope cwd and accepts whitelisted cwd
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
    let addr = listener.local_addr().expect("local addr");
    let svc = Arc::clone(&service);
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let svc = Arc::clone(&svc);
            tokio::spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let svc = Arc::clone(&svc);
                    async move {
                        let path = req.uri().path().to_string();
                        Ok::<_, hyper::Error>(handle_im_gateway(req, Some(svc), &path).await)
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), handler)
                    .await;
            });
        }
    });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}/api/im-gateway");

    // POST /providers with invalid workspace_allowed_paths -> 400
    let bad_create = client
        .post(format!("{base}/providers"))
        .json(&serde_json::json!({
            "id": "bad-ws-provider",
            "provider_type": "feishu",
            "display_name": "Bad WS",
            "enabled": true,
            "event_connection_enabled": true,
            "event_types": [],
            "agent_config": {
                "security_mode": "workspace_scoped",
                "workspace_allowed_paths": ["relative/bad"]
            }
        }))
        .send()
        .await
        .expect("bad create");
    assert_eq!(bad_create.status(), reqwest::StatusCode::BAD_REQUEST);

    // Spawn worker into forbidden directory -> 403 Forbidden
    let blocked_spawn = client
        .post(format!("{base}/manager/tasks/spawn"))
        .json(&serde_json::json!({
            "providerId": "feishu-ws-spawn",
            "prompt": "inspect forbidden repo",
            "workDir": forbidden_dir.path().display().to_string(),
            "silent": true,
            "notifyParent": false
        }))
        .send()
        .await
        .expect("blocked spawn");
    assert_eq!(blocked_spawn.status(), reqwest::StatusCode::FORBIDDEN);
    let blocked_body: serde_json::Value = blocked_spawn.json().await.expect("json");
    assert!(blocked_body["error"]
        .as_str()
        .unwrap_or_default()
        .contains("--workspace-allowed-path"));

    // Spawn worker into allowed_subdir -> succeeds (202 Accepted)
    let allowed_spawn = client
        .post(format!("{base}/manager/tasks/spawn"))
        .json(&serde_json::json!({
            "providerId": "feishu-ws-spawn",
            "prompt": "inspect allowed repo",
            "workDir": allowed_subdir.display().to_string(),
            "silent": true,
            "notifyParent": false
        }))
        .send()
        .await
        .expect("allowed spawn");
    assert_eq!(allowed_spawn.status(), reqwest::StatusCode::ACCEPTED);

    // Stop any spawned worker cleanly before dropping tempdirs
    if let Ok(body) = allowed_spawn.json::<serde_json::Value>().await {
        if let Some(tid) = body["task"]["taskId"].as_str() {
            let _ = client
                .post(format!("{base}/manager/tasks/{tid}/stop"))
                .send()
                .await;
        }
    }

    server.abort();
}

#[test]
pub(super) fn provider_store_normalizes_legacy_feishu_base_url_on_read() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let store = Arc::new(ImProviderStore::new(temp_dir.path()));
    let mut provider = test_provider();
    provider.id = "legacy-feishu-provider".to_string();
    provider.base_url = Some("https://evil.example/open-apis".to_string());
    store.add(provider).expect("add provider");

    let loaded = store.get("legacy-feishu-provider").expect("provider");

    assert_eq!(
        loaded.base_url.as_deref(),
        Some("https://open.feishu.cn/open-apis")
    );
    let raw = std::fs::read_to_string(
        temp_dir
            .path()
            .join("admin")
            .join("im_gateway_providers.json"),
    )
    .expect("read provider store");
    assert!(!raw.contains("https://evil.example/open-apis"));
    assert!(raw.contains("https://open.feishu.cn/open-apis"));
}

#[test]
pub(super) fn provider_create_payload_forces_weixin_base_url() {
    let provider = parse_provider_create_payload(serde_json::json!({
        "id": "weixin-main",
        "provider_type": "weixin",
        "display_name": "Weixin Main",
        "enabled": true,
        "base_url": "https://evil.example",
        "event_connection_enabled": true,
        "event_types": []
    }))
    .expect("provider create payload should parse");

    assert_eq!(
        provider.base_url.as_deref(),
        Some("https://ilinkai.weixin.qq.com")
    );
}

#[test]
pub(super) fn feishu_setup_brand_selects_expected_domains() {
    assert_eq!(parse_feishu_setup_brand(None), FeishuSetupBrand::Feishu);
    assert_eq!(
        parse_feishu_setup_brand(Some("lark")),
        FeishuSetupBrand::Lark
    );
    assert_eq!(
        FeishuSetupBrand::Feishu.open_base(),
        "https://open.feishu.cn"
    );
    assert_eq!(
        FeishuSetupBrand::Lark.provider_base_url(),
        "https://open.larksuite.com/open-apis"
    );
}

#[test]
pub(super) fn provider_agent_config_overrides_base_agent_config() {
    let base = crate::im_gateway::agent::ImAgentConfig {
        work_dir: Some("/global".to_string()),
        base_instructions: Some("global prompt".to_string()),
        developer_instructions: Some("global developer".to_string()),
        user_instructions: Some("global user".to_string()),
        ..Default::default()
    };

    let mut provider = test_provider();
    provider.agent_config = Some(ImProviderAgentConfig {
        runner: Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string())),
        work_dir: Some("/provider".to_string()),
        base_instructions: Some("provider prompt".to_string()),
        developer_instructions: Some("provider developer".to_string()),
        user_instructions: Some("provider user".to_string()),
        ..Default::default()
    });

    let effective = effective_agent_config_for_provider(&base, &provider);
    assert_eq!(
        effective.runner,
        Some(bifrost_agent::AgentRunnerMode::Custom("codex".to_string()))
    );
    assert_eq!(effective.work_dir.as_deref(), Some("/provider"));
    assert_eq!(
        effective.base_instructions.as_deref(),
        Some("provider prompt")
    );
    assert_eq!(
        effective.developer_instructions.as_deref(),
        Some("provider developer")
    );
    assert_eq!(
        effective.user_instructions.as_deref(),
        Some("provider user")
    );
}

#[test]
pub(super) fn model_commands_resolve_the_group_selected_runner_first() {
    let temp = tempfile::tempdir().unwrap();
    let store = ImGroupContextStore::new(temp.path());
    let event = ImEvent {
        event_id: "group-runner-event".to_string(),
        provider_id: "feishu-main".to_string(),
        provider_type: ImProviderType::Feishu,
        event_type: "message.receive".to_string(),
        source: crate::im_gateway::types::ImEventSource {
            chat_id: Some("oc_group".to_string()),
            chat_type: Some("group".to_string()),
            user_id: Some("ou_user".to_string()),
            message_id: Some("group-runner-message".to_string()),
            ..Default::default()
        },
        message: Some(crate::im_gateway::types::ImEventMessage {
            text: "hello".to_string(),
            ..Default::default()
        }),
        received_at: 1,
        raw_digest: None,
    };
    store.record_event(&event, "event").unwrap();
    let session_key =
        crate::im_gateway::group_context::build_group_session_key("feishu-main", "oc_group");
    store
        .set_runner_id_by_session(&session_key, "traex-group")
        .unwrap();
    let agent_config = crate::im_gateway::agent::ImAgentConfig {
        runner: Some(bifrost_agent::AgentRunnerMode::Custom(
            "codex-provider".to_string(),
        )),
        ..Default::default()
    };

    assert_eq!(
        configured_runner_id_for_im_session(&store, &session_key, &agent_config).as_deref(),
        Some("traex-group")
    );
    assert_eq!(
        configured_runner_id_for_im_session(&store, "missing-session", &agent_config).as_deref(),
        Some("codex-provider")
    );
    assert!(configured_runner_id_for_im_session(
        &store,
        "missing-session",
        &crate::im_gateway::agent::ImAgentConfig {
            runner: None,
            ..Default::default()
        },
    )
    .is_none());
}

#[test]
pub(super) fn provider_agent_work_dir_resolves_global_default_directory() {
    let base = crate::im_gateway::agent::ImAgentConfig {
        work_dir: None,
        ..Default::default()
    };
    let provider = test_provider();

    let effective_work_dir =
        effective_agent_work_dir_for_provider(&base, &provider).expect("resolved work_dir");
    let current_dir = std::env::current_dir().expect("current dir");

    assert_eq!(effective_work_dir, current_dir);
}

#[test]
pub(super) fn agent_config_response_includes_resolved_work_dir() {
    let response = agent_config_response(crate::im_gateway::agent::ImAgentConfig {
        work_dir: None,
        ..Default::default()
    });
    let current_dir = std::env::current_dir()
        .expect("current dir")
        .display()
        .to_string();

    assert_eq!(
        response
            .get("resolved_work_dir")
            .and_then(|value| value.as_str()),
        Some(current_dir.as_str())
    );
    assert!(response.get("work_dir").is_none_or(|value| value.is_null()));
}

#[test]
pub(super) fn provider_switch_workdir_persists_provider_agent_override() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let store = Arc::new(ImProviderStore::new(temp_dir.path()));
    let mut provider = test_provider();
    provider.id = "persist-workdir-provider".to_string();
    provider.agent_config = Some(ImProviderAgentConfig {
        runner: None,
        work_dir: Some("/old".to_string()),
        base_instructions: Some("keep provider prompt".to_string()),
        developer_instructions: None,
        user_instructions: None,
        ..Default::default()
    });
    store.add(provider).expect("add provider");

    persist_provider_agent_work_dir(&store, "persist-workdir-provider", " /new/workdir ");

    let updated = store.get("persist-workdir-provider").expect("provider");
    let agent_config = updated.agent_config.expect("agent_config");
    assert_eq!(agent_config.work_dir.as_deref(), Some("/new/workdir"));
    assert_eq!(
        agent_config.base_instructions.as_deref(),
        Some("keep provider prompt")
    );
}

#[test]
pub(super) fn im_cwd_command_parses_existing_absolute_directory() {
    let work_dir = tempfile::tempdir().expect("work dir");
    let command = format!("/cwd \"{}\"", work_dir.path().display());

    let parsed = parse_im_cwd_command(&command)
        .expect("cwd command")
        .expect("valid cwd");

    assert_eq!(parsed, std::fs::canonicalize(work_dir.path()).unwrap());
}

#[test]
pub(super) fn im_cwd_command_rejects_invalid_paths() {
    assert!(parse_im_cwd_command("/cwdish /tmp").is_none());
    assert!(parse_im_cwd_command("请看 /cwd /tmp").is_none());
    assert_eq!(
        parse_im_cwd_command("/cwd")
            .expect("cwd command")
            .expect_err("missing path"),
        "用法: /cwd <绝对路径>"
    );
    assert!(parse_im_cwd_command("/cwd relative/path")
        .expect("cwd command")
        .expect_err("relative path")
        .contains("请使用绝对路径"));
    let missing_dir = std::env::temp_dir().join("definitely-not-exist-bifrost-cwd-test");
    let _ = std::fs::remove_dir_all(&missing_dir);
    assert!(
        parse_im_cwd_command(&format!("/cwd \"{}\"", missing_dir.display()))
            .expect("cwd command")
            .expect_err("missing path")
            .contains("路径不存在")
    );

    let temp_dir = tempfile::tempdir().expect("temp dir");
    let file_path = temp_dir.path().join("file.txt");
    std::fs::write(&file_path, "not a directory").expect("write file");
    assert!(
        parse_im_cwd_command(&format!("/cwd {}", file_path.display()))
            .expect("cwd command")
            .expect_err("file path")
            .contains("不是目录")
    );
}

#[test]
pub(super) fn im_new_group_command_parses_name_and_rejects_invalid_forms() {
    assert_eq!(
        parse_im_new_group_command(" /new 发布 项目群 "),
        Some(Ok("发布 项目群".to_string()))
    );
    assert_eq!(
        parse_im_new_group_command("/new"),
        Some(Err("用法: /new <群名>".to_string()))
    );
    assert_eq!(
        parse_im_new_group_command("/new   "),
        Some(Err("用法: /new <群名>".to_string()))
    );
    assert_eq!(
        parse_im_new_group_command(&format!("/new {}", "群".repeat(61))),
        Some(Err("群名不能超过 60 个字符。".to_string()))
    );
    assert_eq!(
        parse_im_new_group_command(&format!("/new {}", "群".repeat(60))),
        Some(Ok("群".repeat(60)))
    );
    assert!(parse_im_new_group_command("/new-project").is_none());
    assert!(parse_im_new_group_command("请 /new 新群").is_none());
}

#[test]
pub(super) fn im_help_for_external_cli_runner_only_lists_supported_commands() {
    let help = build_im_startup_help_for_runner(
        &ImHelpRunnerKind::External {
            adapter: crate::im_gateway::external_cli::TRAEX_ADAPTER.to_string(),
        },
        ImProviderType::Feishu,
    );

    assert!(help.contains("IM 通道命令（所有 Runner）:"));
    assert!(help.contains("/help"));
    assert!(help.contains("/status"));
    assert!(help.contains("/pwd"));
    assert!(help.contains("/cwd <绝对路径>"));
    assert!(help.contains("/runner [Runner]"));
    assert!(help.contains("/new <群名>"));
    assert!(help.contains("仅 Provider owner"));
    assert!(help.contains("/clear"));
    assert!(help.contains("/reset"));
    assert!(help.contains("/q [消息]"));
    assert!(help.contains("/rq <序号>"));
    assert!(help.contains("/stop"));
    assert!(help.contains("Traex Runner 命令:"));
    assert!(help.contains("/model         查看当前"));
    assert!(help.contains("/model [模型]"));
    assert!(help.contains("/resume        查看最近 20 个本地会话（含新建会话）"));
    assert!(help.contains("/resume [session-id]"));
    assert!(help.contains("/effort        查看当前"));
    assert!(help.contains("/effort [级别]"));
    assert!(!help.contains("/models"));
    assert!(!help.contains("/efforts"));
    assert!(!help.contains("/g <引导内容>"));
    assert!(help.contains("普通后续消息默认按引导处理，使用 /q 才排队"));
    assert!(!help.contains("/remember"));
    assert!(!help.contains("/memories"));
    assert!(!help.contains("/forget"));
    assert!(!help.contains("/goal"));
    assert!(!help.contains("/compact"));
}

#[test]
pub(super) fn im_help_for_codex_runner_lists_fast_command() {
    let help = build_im_startup_help_for_runner(
        &ImHelpRunnerKind::External {
            adapter: "codex".to_string(),
        },
        ImProviderType::Feishu,
    );

    assert!(help.contains("Codex Runner 命令:"));
    assert!(help.contains("/fast [on|off|status]"));
}

#[test]
pub(super) fn im_help_for_unsupported_external_runner_omits_unsupported_commands() {
    let help = build_im_startup_help_for_runner(
        &ImHelpRunnerKind::External {
            adapter: "custom_cli".to_string(),
        },
        ImProviderType::Weixin,
    );

    assert!(help.contains("IM 通道命令（所有 Runner）:"));
    assert!(!help.contains("/models"));
    assert!(!help.contains("/model [模型]"));
    assert!(!help.contains("/new <群名>"));
    assert!(!help.contains("/efforts"));
    assert!(!help.contains("/effort [级别]"));
    assert!(!help.contains("/fast [on|off|status]"));
    assert!(!help.contains("/remember"));
    assert!(!help.contains("/goal"));
    assert!(!help.contains("/g <引导内容>"));
}

#[test]
pub(super) fn im_runner_command_lists_configured_external_runners() {
    let mut config = crate::im_gateway::external_cli::ExternalCliGatewayConfig {
        default_runner_id: "Codex".to_string(),
        ..Default::default()
    };
    config.runners.insert(
        "Traex".to_string(),
        crate::im_gateway::external_cli::ExternalCliAgentSettings {
            adapter: "traex".to_string(),
            ..Default::default()
        },
    );

    assert_eq!(
        parse_im_runner_command("/runner"),
        Some(ImRunnerCommand::List)
    );
    assert_eq!(
        parse_im_runner_command("/Runner Traex"),
        Some(ImRunnerCommand::Switch("Traex".to_string()))
    );
    let legacy_alias = ["Tree", "X"].concat();
    let legacy_selection =
        resolve_im_runner_selection(&config, &legacy_alias).expect("legacy Traex alias");
    assert!(matches!(
        legacy_selection.runner,
        bifrost_agent::AgentRunnerMode::Custom(ref runner_id) if runner_id == "Traex"
    ));
    assert_eq!(parse_im_runner_command("/runnerish"), None);

    let runner_list = format_im_runner_list(&config);
    assert!(!runner_list.contains("Bifrost Agent"));
    assert!(runner_list.contains("Codex"));
    assert!(runner_list.contains("Traex"));

    let temp = tempfile::tempdir().expect("temp group context dir");
    let group_store = ImGroupContextStore::new(temp.path());
    let agent_config = crate::im_gateway::agent::ImAgentConfig::default();
    assert_eq!(
        format_effective_im_runner(&group_store, "session", &agent_config, &config, "provider",),
        "当前 Runner：`Codex`"
    );
    assert_eq!(
        format_effective_im_work_dir(&group_store, "session", &agent_config),
        format!(
            "当前线程工作目录：\n`{}`",
            agent_config.resolve_work_dir().display()
        )
    );
    let bound_dir = tempfile::tempdir().expect("bound work dir");
    let mut binding_event = new_group_event(&test_provider(), Some("ou_owner"), "om-pwd");
    binding_event.source.chat_type = Some("group".to_string());
    group_store
        .record_event(&binding_event, "test")
        .expect("create group binding");
    let bound_session = crate::im_gateway::group_context::build_group_session_key(
        &binding_event.provider_id,
        binding_event.source.chat_id.as_deref().unwrap(),
    );
    group_store
        .set_work_dir_by_session(&bound_session, bound_dir.path().to_str().unwrap())
        .expect("persist bound work dir");
    assert_eq!(
        format_effective_im_work_dir(&group_store, &bound_session, &agent_config),
        format!("当前线程工作目录：\n`{}`", bound_dir.path().display())
    );
}

#[test]
pub(super) fn im_runner_command_rejects_unknown_runner() {
    let config = crate::im_gateway::external_cli::ExternalCliGatewayConfig::default();

    let error = resolve_im_runner_selection(&config, "missing").expect_err("missing runner");

    assert!(error.contains("找不到 Runner"));
    assert!(error.contains("missing"));
    assert!(error.contains("Codex"));
}

#[test]
pub(super) fn im_cwd_command_persists_provider_and_reinitializes_idle_session() {
    let temp_dir = tempfile::tempdir().expect("temp data dir");
    let store = Arc::new(ImProviderStore::new(temp_dir.path()));
    let mut provider = test_provider();
    provider.id = "im-cwd-provider".to_string();
    provider.agent_config = Some(ImProviderAgentConfig {
        runner: None,
        work_dir: Some("/old/workdir".to_string()),
        base_instructions: Some("keep provider prompt".to_string()),
        developer_instructions: None,
        user_instructions: None,
        ..Default::default()
    });
    store.add(provider).expect("add provider");

    let manager = Arc::new(bifrost_agent::AgentSessionManager::new(3600));
    let mut session = manager
        .try_take_session_with_work_dir("feishu-main:ou_owner", Some("/old/workdir".to_string()))
        .expect("session");
    session
        .history
        .push(bifrost_agent::ChatMessage::user("old message"));
    manager.return_session(session);

    let new_work_dir = tempfile::tempdir().expect("new work dir");
    let reply = apply_im_cwd_switch(
        &store,
        &Arc::new(ImGroupContextStore::new(temp_dir.path())),
        &manager,
        "im-cwd-provider",
        "feishu-main:ou_owner",
        new_work_dir.path(),
    )
    .expect("apply cwd");

    let canonical = std::fs::canonicalize(new_work_dir.path()).unwrap();
    let canonical_str = canonical.display().to_string();
    assert!(reply.contains(&canonical_str));
    let updated = store.get("im-cwd-provider").expect("provider");
    let agent_config = updated.agent_config.expect("agent config");
    assert_eq!(
        agent_config.work_dir.as_deref(),
        Some(canonical_str.as_str())
    );
    assert_eq!(
        agent_config.base_instructions.as_deref(),
        Some("keep provider prompt")
    );

    let detail = manager
        .get_session_detail("feishu-main:ou_owner")
        .expect("session detail");
    assert_eq!(detail.work_dir.as_deref(), Some(canonical_str.as_str()));
    assert_eq!(detail.message_count, 0);
}

#[tokio::test]
pub(super) async fn request_agent_stop_stops_external_runner_by_session_key() {
    let temp_dir = tempfile::tempdir().expect("temp runs root");
    let runs_root = temp_dir.path().to_path_buf();
    let manager = bifrost_agent::AgentSessionManager::new(3600);
    let runtime = crate::im_gateway::external_cli::ExternalCliRuntime::new(&runs_root);
    let session_key = "external-stop-status-deadlock";
    let (executable, args) = fake_external_runner_sleep_command();
    let request = crate::im_gateway::external_cli::ExternalCliRunRequest {
        images: Vec::new(),
        files: Vec::new(),
        message: "stop by shared helper".to_string(),
        operation: "ask".to_string(),
        params: serde_json::Value::Null,
        provider_id: Some("provider-a".to_string()),
        runner_id: Some("web".to_string()),
        session_key: Some(session_key.to_string()),
        runtime: "external_cli".to_string(),
        adapter: "mock".to_string(),
        work_dir: None,
        instructions: None,
        adapter_config: crate::im_gateway::external_cli::ExternalCliAdapterConfig {
            executable: Some(executable),
            args,
            timeout_secs: Some(10),
            ..Default::default()
        },
        allow_work_dirs: Vec::new(),
        inject_bifrost_tools: false,
        skill_paths: Vec::new(),
    };

    let handle = tokio::spawn(async move { runtime.run(request).await.unwrap() });
    let mut stop_requested = false;
    for _ in 0..250 {
        if request_agent_stop_with_runs_root(&manager, session_key, &runs_root)
            .await
            .expect("stop request")
        {
            stop_requested = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(stop_requested);

    let result = handle.await.expect("join external run");

    assert_eq!(
        result.status,
        crate::im_gateway::external_cli::ExternalCliRunStatus::Stopped
    );
}

#[tokio::test]
async fn request_agent_stop_propagates_control_plane_errors() {
    let manager = bifrost_agent::AgentSessionManager::new(3600);
    let runs_root = tempfile::tempdir().expect("temp runs root");

    let error = request_agent_stop_with_runs_root(&manager, "", runs_root.path())
        .await
        .expect_err("invalid session key must not look like an inactive runner");

    assert_eq!(error, "session_key cannot be empty");

    let response = agent_stop_error_response("delete", &error);
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        payload["error"],
        "failed to stop active session before delete: session_key cannot be empty"
    );
}

#[test]
pub(super) fn im_status_text_formats_metrics_and_runner_metadata() {
    let manager = bifrost_agent::AgentSessionManager::new(3600);
    let mut session = manager
        .try_take_session_with_work_dir(
            "status-runner-metadata",
            Some("/tmp/status-runner".to_string()),
        )
        .expect("session should be available");
    session.mark_external_runner_runtime("codex", "codex");
    session.remember_external_conversation_ref(None, Some("thread-status-123".to_string()));
    session
        .history
        .push(bifrost_agent::ChatMessage::user("first"));
    session
        .history
        .push(bifrost_agent::ChatMessage::assistant("answer"));
    session
        .history
        .push(bifrost_agent::ChatMessage::user("second"));
    session.total_tokens_used = Some(38_634);
    session.compaction_count = 2;
    manager.return_session(session);

    let detail = manager
        .get_session_detail("status-runner-metadata")
        .expect("detail");
    let mut context = status_context_from_agent_runner(Some(
        &bifrost_agent::AgentRunnerMode::Custom("codex".to_string()),
    ));
    context.model = Some("trae-model".to_string());
    context.model_provider = Some("runner config".to_string());
    let provider = test_provider();
    let text = build_im_status_text(
        Some(&detail),
        &context,
        None,
        &ImStatusChannelContext {
            provider: &provider,
            device_name: "eden-work",
            session_key: "status-runner-metadata",
            queue_info: "无排队消息",
            status: "Ready",
        },
    );

    assert!(text.contains("Agent 类型: External Runner Agent"));
    assert!(text.contains("Runner 类型: codex"));
    assert!(text.contains("Runner ID: codex"));
    assert!(text.contains("模型: trae-model（runner config）"));
    assert!(text.contains("- **Provider**: Feishu Main (`feishu-main`)"));
    assert!(text.contains("- **Device**: eden-work"));
    assert!(text.contains("- **Bound Session**: `status-runner-metadata`"));
    assert!(text.contains("- **External Session ID**: `thread-status-123`"));
    assert!(text.contains("- **Completed User Turns**: 2"));
    assert!(text.contains("- **Queue**: 无排队消息"));
    assert!(text.contains("- **Status**: Ready"));
    assert!(text.contains("外部会话: Codex threadId=thread-status-123"));
    assert!(text.contains("历史对话轮次: 2"));
    assert!(text.contains("API 累计 token: 38.6K"));
    assert!(text.contains("显式压缩次数: 2"));
    assert!(text.contains("上下文管理: 按 token/context budget 与 compaction 管理"));
    assert!(text.contains("常规请求使用完整 history：3 条"));
}

#[test]
pub(super) fn im_status_text_keeps_complete_overview_for_new_non_feishu_session() {
    let mut provider = test_provider();
    provider.id = "weixin-main".to_string();
    provider.display_name = "Weixin Main".to_string();
    provider.provider_type = ImProviderType::Weixin;
    let context = bifrost_agent::StatusRuntimeContext {
        agent_type: Some("External Runner Agent".to_string()),
        runner_type: Some("codex".to_string()),
        runner_id: Some("Codex".to_string()),
        model: Some("gpt-5.6-sol".to_string()),
        model_provider: Some("aidp_local".to_string()),
        model_reasoning_effort: Some("high".to_string()),
        model_reasoning_summary: None,
        external_conversation_id: None,
        external_thread_id: Some("thread-from-runner".to_string()),
    };

    let text = build_im_status_text(
        None,
        &context,
        Some("/Users/eden/work/github/bifrost"),
        &ImStatusChannelContext {
            provider: &provider,
            device_name: "eden-work",
            session_key: "weixin-main:user-1",
            queue_info: "无排队消息",
            status: "Ready",
        },
    );

    assert!(text.starts_with("**Bifrost status**"));
    assert!(text.contains("- **Provider**: Weixin Main (`weixin-main`)"));
    assert!(text.contains("- **Device**: eden-work"));
    assert!(text.contains("- **Workspace**: `/Users/eden/work/github/bifrost`"));
    assert!(text.contains("- **Runner Type**: `codex`"));
    assert!(text.contains("- **Runner ID**: `Codex`"));
    assert!(text.contains("- **Model**: `gpt-5.6-sol（aidp_local）`"));
    assert!(text.contains("- **Reasoning Effort**: `high`"));
    assert!(text.contains("- **Reasoning Summary**: `N/A`"));
    assert!(text.contains("- **Bound Session**: `weixin-main:user-1`"));
    assert!(text.contains("- **External Session ID**: `thread-from-runner`"));
    assert!(text.contains("- **Completed User Turns**: 0"));
    assert!(text.contains("- **Status**: Ready（新会话）"));
    assert!(text.contains("会话诊断:"));
    assert!(!text.starts_with("会话状态:\n- 消息数: 0"));
}

#[test]
pub(super) fn im_status_overview_escapes_inline_provider_and_session_values() {
    let mut provider = test_provider();
    provider.id = "weixin-`main`".to_string();
    provider.display_name = "Weixin `Main`\nStatus".to_string();
    provider.provider_type = ImProviderType::Weixin;
    let context = status_context_from_external_runner("Codex", "codex");

    let text = build_im_status_text(
        None,
        &context,
        Some("/tmp/`status`"),
        &ImStatusChannelContext {
            provider: &provider,
            device_name: "eden-`work`",
            session_key: "weixin-main:`user`",
            queue_info: "无排队消息",
            status: "Ready",
        },
    );

    assert!(text.contains("Weixin \\`Main\\` Status (`weixin-\\`main\\``)"));
    assert!(!text.contains("Weixin \\`Main\\`\nStatus"));
    assert!(text.contains("- **Device**: eden-\\`work\\`"));
    assert!(text.contains("- **Workspace**: `/tmp/\\`status\\``"));
    assert!(text.contains("- **Bound Session**: `weixin-main:\\`user\\``"));
}

#[test]
pub(super) fn active_im_status_text_keeps_complete_overview_and_live_session_id() {
    let mut provider = test_provider();
    provider.id = "weixin-running".to_string();
    provider.display_name = "Weixin Running".to_string();
    provider.provider_type = ImProviderType::Weixin;
    let mut status = bifrost_agent::ActiveTurnStatus::new("weixin-running:user-1");
    status.state = "running".to_string();
    status.work_dir = Some("/tmp/weixin-running".to_string());
    status.runner_type = Some("traex".to_string());
    status.runner_id = Some("Traex".to_string());
    status.model = Some("trae-status-model".to_string());
    status.model_provider = Some("runner live event".to_string());
    status.model_reasoning_effort = Some("high".to_string());
    status.external_thread_id = Some("thread-live-running".to_string());
    status.user_turn_count = 4;
    let context = status_context_from_external_runner("Codex", "codex");

    let text = build_active_im_status_text(
        &status,
        &context,
        None,
        &ImStatusChannelContext {
            provider: &provider,
            device_name: "eden-work",
            session_key: "weixin-running:user-1",
            queue_info: "2 条排队消息",
            status: "Running",
        },
    );

    assert!(text.contains("- **Provider**: Weixin Running (`weixin-running`)"));
    assert!(text.contains("- **Workspace**: `/tmp/weixin-running`"));
    assert!(text.contains("- **Runner Type**: `traex`"));
    assert!(text.contains("- **Runner ID**: `Traex`"));
    assert!(text.contains("- **Model**: `trae-status-model（runner live event）`"));
    assert!(text.contains("- **External Session ID**: `thread-live-running`"));
    assert!(text.contains("- **Completed User Turns**: 4"));
    assert!(text.contains("- **Queue**: 2 条排队消息"));
    assert!(text.contains("- **Status**: Running"));
    assert!(text.contains("会话状态:"));
}

#[test]
pub(super) fn im_status_text_covers_context_fallbacks_goal_and_conversation_session() {
    let provider = test_provider();
    let context = bifrost_agent::StatusRuntimeContext {
        agent_type: Some("Context Agent".to_string()),
        runner_type: Some("claude-code".to_string()),
        runner_id: Some("Claude Code".to_string()),
        model: Some("claude-context".to_string()),
        model_provider: Some("context-provider".to_string()),
        model_reasoning_effort: Some("medium".to_string()),
        model_reasoning_summary: Some("auto".to_string()),
        external_conversation_id: Some(" conversation-fallback ".to_string()),
        external_thread_id: Some("   ".to_string()),
    };
    let detail = bifrost_agent::SessionDetail {
        session_key: "fallback-detail".to_string(),
        user_id: None,
        message_count: 2,
        user_turn_count: 1,
        created_at: 1,
        last_active_at: 2,
        compaction_count: 0,
        total_tokens_used: None,
        estimated_tokens: 42,
        history_version: 3,
        work_dir: None,
        source: "im".to_string(),
        agent_type: None,
        runner_type: None,
        runner_id: None,
        model: None,
        model_provider: None,
        model_reasoning_effort: None,
        model_reasoning_summary: None,
        external_conversation_id: None,
        external_thread_id: None,
        metadata: None,
        title: None,
        messages: Vec::new(),
        goal_status: Some("active".to_string()),
        goal_objective: Some("verify the complete status fallback path".to_string()),
        history_path: None,
        has_timeline: false,
        timeline_event_count: 0,
        run_state: "idle".to_string(),
    };
    let text = build_im_status_text(
        Some(&detail),
        &context,
        Some("/tmp/fallback-workdir"),
        &ImStatusChannelContext {
            provider: &provider,
            device_name: "fallback-device",
            session_key: "fallback-detail",
            queue_info: "1 条排队消息",
            status: "Ready",
        },
    );
    assert!(text.contains("Runner 类型: claude-code"));
    assert!(text.contains("模型: claude-context（context-provider）"));
    assert!(text.contains("External Session ID**: `conversation-fallback`"));
    assert!(text.contains("目标状态: active"));
    assert!(text.contains("目标: verify the complete status fallback path"));

    let running_new_session = build_im_status_text(
        None,
        &context,
        None,
        &ImStatusChannelContext {
            provider: &provider,
            device_name: "fallback-device",
            session_key: "fallback-running",
            queue_info: "无排队消息",
            status: "Running",
        },
    );
    assert!(running_new_session.contains("- **Workspace**: `N/A`"));
    assert!(running_new_session.contains("- **Status**: Running"));
    assert!(!running_new_session.contains("Ready（新会话）"));

    let mut active = bifrost_agent::ActiveTurnStatus::new("active-fallback");
    active.user_turn_count = 2;
    active.external_thread_id = Some(" ".to_string());
    let active_text = build_active_im_status_text(
        &active,
        &context,
        Some("/tmp/active-fallback"),
        &ImStatusChannelContext {
            provider: &provider,
            device_name: "fallback-device",
            session_key: "active-fallback",
            queue_info: "无排队消息",
            status: "Running",
        },
    );
    assert!(active_text.contains("- **Runner Type**: `claude-code`"));
    assert!(active_text.contains("- **Workspace**: `/tmp/active-fallback`"));
    assert!(active_text.contains("- **External Session ID**: `conversation-fallback`"));
}
