use super::*;

fn input(url: &str) -> RegisterPageInput {
    RegisterPageInput {
        url: url.to_string(),
        origin: "http://example.test".to_string(),
        traffic_id: "101".to_string(),
        mode: DevtoolsMode::Control,
        matched_rule: Some(MatchedDevtoolsRule {
            pattern: "example.test".to_string(),
            raw: Some("example.test devtools://".to_string()),
            line: Some(1),
            evaluate_allowlist: Vec::new(),
        }),
    }
}

fn read_input(url: &str) -> RegisterPageInput {
    RegisterPageInput {
        url: url.to_string(),
        origin: "http://example.test".to_string(),
        traffic_id: "102".to_string(),
        mode: DevtoolsMode::Read,
        matched_rule: Some(MatchedDevtoolsRule {
            pattern: "example.test".to_string(),
            raw: Some("example.test devtools://mode=read".to_string()),
            line: Some(2),
            evaluate_allowlist: Vec::new(),
        }),
    }
}

fn network_input(url: &str, client_req_id: Option<&str>, status: u16) -> NetworkEventInput {
    NetworkEventInput {
        url: url.to_string(),
        method: Some("GET".to_string()),
        status: Some(status),
        resource_type: Some("Fetch".to_string()),
        client_req_id: client_req_id.map(str::to_string),
        query_params: Vec::new(),
        request_headers: Vec::new(),
        response_headers: Vec::new(),
        from_cache: Some(false),
        ..Default::default()
    }
}

#[test]
fn test_proxied_page_registry_records_document_request_with_devtools_rule() {
    let broker = BrowserDebugBroker::new();
    let (page_id, token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));

    let pages = broker.list_pages(true);
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].page_id, page_id);
    assert_eq!(pages[0].state, DebugPageState::Candidate);
    assert_eq!(pages[0].traffic_ids, vec!["101".to_string()]);
    assert!(!token.is_empty());
    assert!(
        broker.list_debuggable_pages(true).is_empty(),
        "unconnected candidates must not be shown as selectable DevTools pages"
    );
}

#[test]
fn test_page_bridge_hello_marks_page_discoverable() {
    let broker = BrowserDebugBroker::new();
    let (page_id, token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));

    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token,
                scope: None,
                request_id: None,
                tab_id: Some("tab-a".to_string()),
                title: Some("Fixture".to_string()),
                url: None,
                user_agent: Some("Mobile Safari".to_string()),
                dom_snapshot: Some("<html></html>".to_string()),
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("bridge hello");

    let page = broker.list_pages(true).remove(0);
    assert_eq!(page.title.as_deref(), Some("Fixture"));
    assert_eq!(page.state, DebugPageState::Discoverable);
    assert_eq!(page.user_agent.as_deref(), Some("Mobile Safari"));
}

#[test]
fn test_page_bridge_close_hides_stale_page_from_debuggable_list() {
    let broker = BrowserDebugBroker::new();
    let (page_id, token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: token.clone(),
                scope: None,
                request_id: None,
                tab_id: Some("tab-a".to_string()),
                title: Some("Fixture".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: None,
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("bridge hello");

    broker
        .bridge_close(&page_id, BridgeClosePayload { token })
        .expect("bridge close");

    let stale_page = broker.list_pages(true).remove(0);
    assert_eq!(stale_page.state, DebugPageState::Stale);
    assert!(
        broker.list_debuggable_pages(true).is_empty(),
        "stale pages must not remain selectable"
    );
}

#[test]
fn test_page_bridge_reload_migrates_open_session_to_new_page_id() {
    let broker = BrowserDebugBroker::new();
    let (old_page_id, old_token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));
    broker
        .bridge_hello(
            &old_page_id,
            BridgeHelloPayload {
                token: old_token.clone(),
                scope: None,
                request_id: None,
                tab_id: Some("tab-a".to_string()),
                title: Some("Before".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: Some("<html><body>before</body></html>".to_string()),
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("old bridge hello");
    let session = broker.open_session(&old_page_id).expect("session");
    broker
        .bridge_close(&old_page_id, BridgeClosePayload { token: old_token })
        .expect("old bridge close");

    let (new_page_id, new_token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));
    broker
        .bridge_hello(
            &new_page_id,
            BridgeHelloPayload {
                token: new_token,
                scope: None,
                request_id: None,
                tab_id: Some("tab-a".to_string()),
                title: Some("After".to_string()),
                url: Some("http://example.test/devtools/basic.html?after=1".to_string()),
                user_agent: None,
                dom_snapshot: Some("<html><body>after</body></html>".to_string()),
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("new bridge hello");

    let snapshot = broker.snapshot(&session.session_id).expect("snapshot");
    assert_eq!(snapshot["page"]["page_id"], new_page_id);
    assert_eq!(snapshot["page"]["title"], "After");
    assert_eq!(broker.list_debuggable_pages(true).len(), 1);
    assert!(broker.get_page(&old_page_id).is_none());
}

#[test]
fn test_page_bridge_same_tab_id_keeps_concurrent_pages_separate() {
    let broker = BrowserDebugBroker::new();
    let (first_page_id, first_token) =
        broker.register_page_candidate(input("http://example.test/assistant"));
    broker
        .bridge_hello(
            &first_page_id,
            BridgeHelloPayload {
                token: first_token.clone(),
                scope: None,
                request_id: None,
                tab_id: Some("cloned-tab".to_string()),
                title: Some("Assistant A".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: None,
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("first hello");
    let (tx, _rx) = mpsc::channel(1);
    broker
        .bridge_ws_attach(&first_page_id, &first_token, tx)
        .expect("attach");

    let (second_page_id, second_token) =
        broker.register_page_candidate(input("http://example.test/assistant"));
    broker
        .bridge_hello(
            &second_page_id,
            BridgeHelloPayload {
                token: second_token,
                scope: None,
                request_id: None,
                tab_id: Some("cloned-tab".to_string()),
                title: Some("Assistant B".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: None,
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("second hello");

    let pages = broker.list_debuggable_pages(true);
    assert_eq!(pages.len(), 2);
    assert!(pages.iter().any(|page| page.page_id == first_page_id));
    assert!(pages.iter().any(|page| page.page_id == second_page_id));
}

#[test]
fn test_page_bridge_rejects_token_replay_or_mismatch() {
    let broker = BrowserDebugBroker::new();
    let (page_id, _token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));

    let result = broker.bridge_hello(
        &page_id,
        BridgeHelloPayload {
            token: "wrong".to_string(),
            scope: None,
            request_id: None,
            tab_id: Some("tab-a".to_string()),
            title: Some("Fixture".to_string()),
            url: None,
            user_agent: None,
            dom_snapshot: None,
            dom_tree: None,
            storage: None,
            console: Vec::new(),
            network: Vec::new(),
            ..Default::default()
        },
    );

    assert!(result.is_err());
    assert_eq!(broker.list_pages(true)[0].state, DebugPageState::Candidate);
}

#[test]
fn test_page_bridge_seq_dedupes_replayed_messages() {
    let broker = BrowserDebugBroker::new();
    let (page_id, _token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));

    assert!(broker.remember_bridge_seq(&page_id, 42));
    assert!(
        !broker.remember_bridge_seq(&page_id, 42),
        "replayed bridge messages with the same seq must not be processed twice"
    );
    assert!(broker.remember_bridge_seq(&page_id, 43));
}

#[test]
fn test_page_bridge_network_cache_dedupes_snapshot_replay_by_client_req_id() {
    let broker = BrowserDebugBroker::new();
    let (page_id, token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));
    let event = network_input(
        "http://example.test/devtools/api/ping?case=basic",
        Some("client-req-1"),
        200,
    );

    broker
        .bridge_network(
            &page_id,
            BridgeNetworkPayload {
                token: token.clone(),
                event: event.clone(),
            },
        )
        .expect("live network event");
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token,
                scope: Some("full".to_string()),
                request_id: None,
                tab_id: Some("tab-a".to_string()),
                title: Some("Fixture".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: None,
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: vec![event],
                ..Default::default()
            },
        )
        .expect("bridge hello");

    let page = broker.get_page(&page_id).expect("page");
    let ping_events: Vec<_> = page
        .network_events
        .iter()
        .filter(|event| event.url.contains("/devtools/api/ping?case=basic"))
        .collect();
    assert_eq!(
        ping_events.len(),
        1,
        "snapshot refreshes must not duplicate a frontend bridge network event"
    );
    assert_eq!(
        ping_events[0].client_req_id.as_deref(),
        Some("client-req-1")
    );
}

#[test]
fn test_page_bridge_network_cache_prefers_client_req_event_over_performance_fallback() {
    let mut events = Vec::new();
    merge_network_event(
            &mut events,
            network_event_from_input(network_input(
                "http://example.test/devtools/static.js?__bifrost_client_req_id=client-req-2&case=asset#hash",
                None,
                0,
            ))
            .expect("fallback event"),
        );
    merge_network_event(
        &mut events,
        network_event_from_input(network_input(
            "http://example.test/devtools/static.js?case=asset",
            Some("client-req-2"),
            200,
        ))
        .expect("mapped event"),
    );

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].client_req_id.as_deref(), Some("client-req-2"));
    assert_eq!(events[0].status, Some(200));
    assert_eq!(
        events[0].url,
        "http://example.test/devtools/static.js?case=asset"
    );
}

#[test]
fn test_page_bridge_live_queues_are_bounded() {
    assert!(bridge_command_queue_capacity() > 0);
    assert!(session_live_queue_capacity() > 0);
    assert!(
        session_live_queue_capacity() <= 1024,
        "WebUI live queues must remain bounded to protect the admin process from slow consumers"
    );
}

#[tokio::test]
async fn test_runtime_evaluate_allowed_for_default_session_scope() {
    let broker = BrowserDebugBroker::new();
    let (page_id, token) =
        broker.register_page_candidate(input("http://example.test/devtools/basic.html"));
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token,
                scope: None,
                request_id: None,
                tab_id: Some("tab-a".to_string()),
                title: Some("Fixture".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: None,
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("bridge hello");
    let session = broker.open_session(&page_id).expect("session");

    let result = broker
        .command(
            &session.session_id,
            "runtime.evaluate",
            serde_json::json!({"expression": "document.title"}),
        )
        .await;

    assert!(
        result.unwrap_err().contains("timed out"),
        "runtime.evaluate should be queued even for legacy read-mode pages"
    );
}

#[tokio::test]
async fn test_resolve_page_supports_exact_prefix_tab_id_and_reload_migration() {
    let broker = BrowserDebugBroker::new();
    let (old_page_id, old_token) =
        broker.register_page_candidate(input("https://app.test/dashboard"));
    broker
        .bridge_hello(
            &old_page_id,
            BridgeHelloPayload {
                token: old_token,
                scope: None,
                request_id: None,
                tab_id: Some("stable-tab-1".to_string()),
                title: Some("Dash v1".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: Some("<html><body>v1</body></html>".to_string()),
                dom_tree: Some(serde_json::json!({"nodeId": 1, "nodeName": "#document"})),
                storage: Some(StorageSnapshot {
                    local_storage: vec![("k".to_string(), "v".to_string())],
                    session_storage: vec![("s".to_string(), "1".to_string())],
                    cookies: vec![("sid".to_string(), "abc".to_string())],
                }),
                console: vec![
                    ConsoleMessage {
                        level: "error".to_string(),
                        text: "boom".to_string(),
                        at_ms: 1,
                        ..Default::default()
                    },
                    ConsoleMessage {
                        level: "warn".to_string(),
                        text: "careful".to_string(),
                        at_ms: 2,
                        ..Default::default()
                    },
                ],
                network: vec![NetworkEventInput {
                    url: "https://app.test/api/fail".to_string(),
                    method: Some("GET".to_string()),
                    status: Some(500),
                    resource_type: Some("fetch".to_string()),
                    client_req_id: Some("req-500".to_string()),
                    from_cache: Some(false),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .expect("old hello");

    let (found, migrated) = broker.resolve_page(&old_page_id).expect("exact");
    assert_eq!(found.page_id, old_page_id);
    assert!(migrated.is_none());

    let (by_tab, _) = broker.resolve_page("stable-tab-1").expect("tab_id");
    assert_eq!(by_tab.page_id, old_page_id);

    let (by_prefix, _) = broker
        .resolve_page(&old_page_id[..8])
        .expect("unique prefix");
    assert_eq!(by_prefix.page_id, old_page_id);

    let summary = broker.page_summary(&found);
    assert_eq!(summary.console_count, 2);
    assert_eq!(summary.console_error_count, 1);
    assert_eq!(summary.console_warn_count, 1);
    assert_eq!(summary.network_count, 1);
    assert_eq!(summary.network_error_count, 1);
    assert!(summary.has_dom);
    assert_eq!(summary.cookies_count, 1);
    assert_eq!(summary.local_storage_count, 1);
    assert_eq!(summary.session_storage_count, 1);

    let (new_page_id, new_token) =
        broker.register_page_candidate(input("https://app.test/dashboard"));
    broker
        .bridge_hello(
            &new_page_id,
            BridgeHelloPayload {
                token: new_token,
                scope: None,
                request_id: None,
                tab_id: Some("stable-tab-1".to_string()),
                title: Some("Dash v2".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: None,
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("new hello");

    let (resolved, migrated_from) = broker
        .resolve_page(&old_page_id)
        .expect("migrated resolution");
    assert_eq!(resolved.page_id, new_page_id);
    assert_eq!(migrated_from.as_deref(), Some(old_page_id.as_str()));

    let scoped = broker
        .page_snapshot(&old_page_id, Some("console"))
        .expect("scoped console snapshot");
    assert_eq!(scoped["scope"], "console");
    assert_eq!(scoped["migrated_from"], old_page_id);
    assert!(scoped.get("dom_tree").is_none());

    assert!(broker.resolve_page("").is_err());
    assert!(broker.resolve_page("pg_missing").is_err());
}

#[tokio::test]
async fn test_refresh_page_snapshot_and_dom_query_and_session_close() {
    let broker = Arc::new(BrowserDebugBroker::new());
    let (page_id, token) = broker.register_page_candidate(input("https://app.test/live"));
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: token.clone(),
                scope: None,
                request_id: None,
                tab_id: Some("tab-live".to_string()),
                title: Some("Live".to_string()),
                url: None,
                user_agent: None,
                dom_snapshot: None,
                dom_tree: None,
                storage: None,
                console: Vec::new(),
                network: Vec::new(),
                ..Default::default()
            },
        )
        .expect("hello");

    let session = broker.open_session(&page_id).expect("session");
    let status = broker.status_summary();
    assert_eq!(status.online_pages, 1);
    assert_eq!(status.attached_pages, 1);
    assert_eq!(status.active_sessions, 1);
    assert!(broker.close_session(&session.session_id));
    assert!(!broker.close_session(&session.session_id));
    assert_eq!(broker.status_summary().active_sessions, 0);

    // Without connected bridge WS, refresh returns error immediately
    assert!(broker
        .refresh_page_snapshot(&page_id, Some("elements".to_string()), Some(200))
        .await
        .unwrap_err()
        .contains("not connected"));

    let (tx, mut rx) = mpsc::channel(16);
    broker
        .bridge_ws_attach(&page_id, &token, tx)
        .expect("attach bridge");

    let b1 = broker.clone();
    let pid1 = page_id.clone();
    let tok1 = token.clone();
    let responder = tokio::spawn(async move {
        if let Some(BridgeServerMessage::SnapshotRequest { scope, request_id }) = rx.recv().await {
            assert_eq!(scope.as_deref(), Some("elements"));
            let _ = b1.bridge_hello(
                &pid1,
                BridgeHelloPayload {
                    token: tok1.clone(),
                    scope,
                    request_id,
                    tab_id: Some("tab-live".to_string()),
                    title: Some("Live Fresh".to_string()),
                    url: None,
                    user_agent: None,
                    dom_snapshot: Some("<html><body>fresh</body></html>".to_string()),
                    dom_tree: Some(serde_json::json!({"nodeId": 1, "nodeName": "#document"})),
                    storage: None,
                    console: Vec::new(),
                    network: Vec::new(),
                    ..Default::default()
                },
            );
        }
        if let Some(BridgeServerMessage::DomQuery { command }) = rx.recv().await {
            assert_eq!(command.action, "query");
            assert_eq!(command.selector.as_deref(), Some("button.primary"));
            let _ = b1.bridge_eval_result(
                &pid1,
                BridgeEvalResultPayload {
                    token: tok1.clone(),
                    eval_id: command.eval_id,
                    result: Some(serde_json::json!({"total": 1, "returned": 1, "nodes": []})),
                    exception: None,
                },
            );
        }
        if let Some(BridgeServerMessage::Eval { command }) = rx.recv().await {
            assert_eq!(command.max_result_chars, Some(8192));
            let _ = b1.bridge_eval_result(
                &pid1,
                BridgeEvalResultPayload {
                    token: tok1.clone(),
                    eval_id: command.eval_id,
                    result: Some(
                        serde_json::json!({"type": "string", "value": "ok", "description": "ok"}),
                    ),
                    exception: None,
                },
            );
        }
    });

    let refreshed = broker
        .refresh_page_snapshot(&page_id, Some("elements".to_string()), Some(2000))
        .await
        .expect("fresh snapshot");
    assert_eq!(refreshed["scope"], "elements");
    assert_eq!(refreshed["dom_snapshot"], "<html><body>fresh</body></html>");

    let queried = broker
        .command_for_page(
            &page_id,
            "dom.query",
            serde_json::json!({"selector": "button.primary", "limit": 5, "include_rect": true}),
            Some("cli:test".to_string()),
        )
        .await
        .expect("dom.query");
    assert_eq!(queried["total"], 1);

    let eval_res = broker
        .command_for_page(
            &page_id,
            "runtime.evaluate",
            serde_json::json!({"expression": "'ok'", "timeout_ms": 2000, "max_result_chars": 8192}),
            Some("cli:test".to_string()),
        )
        .await
        .expect("runtime.evaluate");
    assert_eq!(eval_res["value"], "ok");

    let audit = broker.list_evaluate_audit(Some(10), None);
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].caller_client_id.as_deref(), Some("cli:test"));

    responder.await.expect("responder");
}

#[tokio::test]
async fn test_devtools_commands_edge_paths_and_status_variants() {
    let broker = Arc::new(BrowserDebugBroker::new());
    let (p1, t1) = broker.register_page_candidate(RegisterPageInput {
        url: "https://edge.test/a".to_string(),
        origin: "https://edge.test".to_string(),
        traffic_id: "tr-e1".to_string(),
        mode: DevtoolsMode::Control,
        matched_rule: Some(MatchedDevtoolsRule {
            pattern: "edge.test".to_string(),
            raw: None,
            line: Some(1),
            evaluate_allowlist: vec!["^allowed$".to_string()],
        }),
    });
    let (p2, t2) = broker.register_page_candidate(input("https://edge.test/b"));
    let (p_cand, _) = broker.register_page_candidate(input("https://edge.test/cand"));
    let (p_stale, t_stale) = broker.register_page_candidate(input("https://edge.test/stale"));

    for (pid, tok, tab) in [
        (&p1, &t1, "t-1"),
        (&p2, &t2, "t-2"),
        (&p_stale, &t_stale, "t-stale"),
    ] {
        broker
            .bridge_hello(
                pid,
                BridgeHelloPayload {
                    token: tok.clone(),
                    scope: None,
                    request_id: None,
                    tab_id: Some(tab.to_string()),
                    title: Some("Edge".to_string()),
                    url: None,
                    user_agent: None,
                    dom_snapshot: None,
                    dom_tree: None,
                    storage: None,
                    console: Vec::new(),
                    network: Vec::new(),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    broker
        .bridge_close(&p_stale, BridgeClosePayload { token: t_stale })
        .unwrap();

    // Ambiguous prefix "pg_" matches p1 and p2
    assert!(broker
        .resolve_page("pg_")
        .unwrap_err()
        .contains("ambiguous"));
    let st = broker.status_summary();
    assert_eq!(st.online_pages, 2);
    assert_eq!(st.candidate_pages, 1);
    assert_eq!(st.stale_pages, 1);
    let _ = p_cand;

    // Disconnected bridge errors for dom.snapshot and dom.query
    assert!(broker
        .command_for_page(&p1, "dom.snapshot", serde_json::json!({}), None)
        .await
        .unwrap_err()
        .contains("not connected"));
    assert!(broker
        .command_for_page(
            &p1,
            "dom.query",
            serde_json::json!({"selector": "div"}),
            None
        )
        .await
        .unwrap_err()
        .contains("not connected"));

    // Allowlist rejection
    assert!(broker
        .command_for_page(
            &p1,
            "runtime.evaluate",
            serde_json::json!({"expression": "blocked()"}),
            Some("cli:edge".to_string()),
        )
        .await
        .unwrap_err()
        .contains("allowlist"));

    // Unsupported command
    assert!(broker
        .command_for_page(&p1, "unknown.cmd", serde_json::json!({}), None)
        .await
        .unwrap_err()
        .contains("unsupported"));

    // Attach bridge and test dom.snapshot, dom.highlight, dom.hide_highlight, dom.inspect,
    // storage.set, storage.delete, dom.styles, runtime.evaluate exception, and refresh timeout
    let (tx, mut rx) = mpsc::channel(32);
    broker.bridge_ws_attach(&p1, &t1, tx).unwrap();

    let b = broker.clone();
    let pid_bg = p1.clone();
    let tok_bg = t1.clone();
    let responder = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            match msg {
                BridgeServerMessage::DomQuery { command } => {
                    let _ = b.bridge_eval_result(
                        &pid_bg,
                        BridgeEvalResultPayload {
                            token: tok_bg.clone(),
                            eval_id: command.eval_id,
                            result: Some(
                                serde_json::json!({"tag": "div", "styles": {"color": "red"}}),
                            ),
                            exception: None,
                        },
                    );
                }
                BridgeServerMessage::Eval { command } => {
                    if command.expression == "allowed" {
                        let _ = b.bridge_eval_result(
                            &pid_bg,
                            BridgeEvalResultPayload {
                                token: tok_bg.clone(),
                                eval_id: command.eval_id,
                                result: None,
                                exception: Some(
                                    "ReferenceError: allowed is not defined".to_string(),
                                ),
                            },
                        );
                    } else {
                        let _ = b.bridge_eval_result(
                            &pid_bg,
                            BridgeEvalResultPayload {
                                token: tok_bg.clone(),
                                eval_id: command.eval_id,
                                result: Some(serde_json::json!({"type": "string", "value": "ok"})),
                                exception: None,
                            },
                        );
                    }
                }
                BridgeServerMessage::Overlay { .. } => {}
                BridgeServerMessage::SnapshotRequest { .. } => {
                    // intentionally do not reply so refresh timeout path is exercised
                }
            }
        }
    });

    assert!(broker
        .command_for_page(&p1, "dom.snapshot", serde_json::json!({}), None)
        .await
        .is_ok());
    assert!(broker
        .command_for_page(
            &p1,
            "dom.highlight",
            serde_json::json!({"node_id": 2}),
            None
        )
        .await
        .is_ok());
    assert!(broker
        .command_for_page(&p1, "dom.hide_highlight", serde_json::json!({}), None)
        .await
        .is_ok());
    assert!(broker
        .command_for_page(&p1, "dom.inspect", serde_json::json!({}), None)
        .await
        .is_ok());
    let styles = broker
        .command_for_page(
            &p1,
            "dom.styles",
            serde_json::json!({"node_id": 2, "props": ["color"]}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(styles["styles"]["color"], "red");
    assert!(broker
        .command_for_page(
            &p1,
            "storage.set",
            serde_json::json!({"area": "local_storage", "key": "k", "value": "v"}),
            None,
        )
        .await
        .is_ok());
    assert!(broker
        .command_for_page(
            &p1,
            "storage.delete",
            serde_json::json!({"area": "local_storage", "key": "k"}),
            None,
        )
        .await
        .is_ok());
    let exc = broker
        .command_for_page(
            &p1,
            "runtime.evaluate",
            serde_json::json!({"expression": "allowed"}),
            None,
        )
        .await
        .unwrap();
    assert!(exc["exception"]
        .as_str()
        .unwrap()
        .contains("ReferenceError"));

    // Refresh timeout path
    assert!(broker
        .refresh_page_snapshot(&p1, Some("storage".to_string()), Some(120))
        .await
        .unwrap_err()
        .contains("timed out"));

    // Scoped snapshots for network & storage
    let s_net = broker.page_snapshot(&p1, Some("network")).unwrap();
    assert_eq!(s_net["scope"], "network");
    let s_sto = broker.page_snapshot(&p1, Some("storage")).unwrap();
    assert_eq!(s_sto["scope"], "storage");

    broker.bridge_ws_detach(&p1);
    responder.await.unwrap();
}

#[tokio::test]
async fn test_full_control_allows_runtime_evaluate_and_storage_writes_without_read_only_lockout() {
    let broker = std::sync::Arc::new(BrowserDebugBroker::new());
    let (page_id, token) = broker.register_page_candidate(read_input("https://app.test/full"));
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: token.clone(),
                tab_id: Some("tab-full".to_string()),
                ..Default::default()
            },
        )
        .expect("hello");
    let page = broker.get_page(&page_id).unwrap();
    assert_eq!(page.capabilities.runtime_evaluate, "supported");

    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    broker.bridge_ws_attach(&page_id, &token, tx).unwrap();
    let b_resp = broker.clone();
    let pid_resp = page_id.clone();
    let tok_resp = token.clone();
    let responder = tokio::spawn(async move {
        for _ in 0..3 {
            if let Some(BridgeServerMessage::Eval { command }) = rx.recv().await {
                b_resp
                    .bridge_eval_result(
                        &pid_resp,
                        BridgeEvalResultPayload {
                            token: tok_resp.clone(),
                            eval_id: command.eval_id,
                            result: Some(serde_json::json!({"ok": true})),
                            exception: None,
                        },
                    )
                    .unwrap();
            }
        }
    });

    let eval_ok = broker
        .command_for_page(
            &page_id,
            "runtime.evaluate",
            serde_json::json!({"expression": "1+1"}),
            None,
        )
        .await
        .expect("runtime.evaluate must not be locked out");
    assert_eq!(eval_ok["ok"], serde_json::json!(true));

    let set_ok = broker
        .command_for_page(
            &page_id,
            "storage.set",
            serde_json::json!({"area": "localStorage", "key": "a", "value": "b"}),
            None,
        )
        .await
        .expect("storage.set must not be locked out");
    assert_eq!(set_ok["updated"], serde_json::json!(true));

    let del_ok = broker
        .command_for_page(
            &page_id,
            "storage.delete",
            serde_json::json!({"area": "cookies", "key": "sid"}),
            None,
        )
        .await
        .expect("storage.delete must not be locked out");
    assert_eq!(del_ok["deleted"], serde_json::json!(true));

    broker.bridge_ws_detach(&page_id);
    responder.await.unwrap();
}

#[test]
fn test_console_dedupes_replayed_hello_and_preserves_distinct_cross_origin_requests() {
    let broker = BrowserDebugBroker::new();
    let (page_id, token) = broker.register_page_candidate(input("https://spa.test/"));
    let msg = ConsoleMessage {
        level: "error".to_string(),
        text: "TypeError: boom".to_string(),
        at_ms: 1000,
        msg_id: Some(1),
        source: Some("exception".to_string()),
        stack: Some("TypeError: boom\n    at main.js:12:4".to_string()),
        ..Default::default()
    };
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: token.clone(),
                tab_id: Some("tab-dedup".to_string()),
                console: vec![msg.clone()],
                network: vec![
                    NetworkEventInput {
                        url: "https://api.other.test/items".to_string(),
                        method: Some("POST".to_string()),
                        status: Some(500),
                        resource_type: Some("Fetch".to_string()),
                        local_req_id: Some("local-1".to_string()),
                        duration_ms: Some(42),
                        ..Default::default()
                    },
                    NetworkEventInput {
                        url: "https://api.other.test/items".to_string(),
                        method: Some("POST".to_string()),
                        status: Some(200),
                        resource_type: Some("Fetch".to_string()),
                        local_req_id: Some("local-2".to_string()),
                        duration_ms: Some(18),
                        ..Default::default()
                    },
                ],
                dom_version: Some(3),
                device_metrics: Some(serde_json::json!({"viewport_width": 390, "dpr": 3})),
                transport: Some("http_poll".to_string()),
                ..Default::default()
            },
        )
        .expect("first hello");

    // Replay same console message on second hello — must NOT duplicate
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: token.clone(),
                tab_id: Some("tab-dedup".to_string()),
                console: vec![msg],
                ..Default::default()
            },
        )
        .expect("second hello");

    let page = broker.get_page(&page_id).expect("page");
    assert_eq!(
        page.console_messages.len(),
        1,
        "replayed console must not duplicate"
    );
    assert_eq!(
        page.console_messages[0].source.as_deref(),
        Some("exception")
    );
    assert_eq!(
        page.network_events.len(),
        2,
        "distinct cross-origin calls must not overwrite each other"
    );
    assert_eq!(page.network_events[0].status, Some(500));
    assert_eq!(page.network_events[1].status, Some(200));
    assert_eq!(page.dom_version, 3);
    assert_eq!(page.bridge_transport.as_deref(), Some("http_poll"));

    let snap = broker
        .page_snapshot(&page_id, Some("full"))
        .expect("snapshot");
    assert_eq!(snap["capture_window"]["dom_version"], serde_json::json!(3));
    assert_eq!(
        snap["capture_window"]["bridge_transport"],
        serde_json::json!("http_poll")
    );
}

#[tokio::test]
async fn test_http_poll_fallback_handles_dom_query_eval_and_snapshot_refresh() {
    let broker = Arc::new(BrowserDebugBroker::new());
    let (page_id, token) = broker.register_page_candidate(input("https://webview.test/"));
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: token.clone(),
                tab_id: Some("tab-webview".to_string()),
                transport: Some("http_poll".to_string()),
                ..Default::default()
            },
        )
        .expect("hello");

    let b = broker.clone();
    let pid = page_id.clone();
    let task = tokio::spawn(async move {
        b.command_for_page(
            &pid,
            "dom.styles",
            serde_json::json!({"selector": "#app", "timeout_ms": 2000}),
            None,
        )
        .await
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let polled = broker
        .bridge_poll_commands(
            &page_id,
            BridgeEvalPollPayload {
                token: token.clone(),
            },
        )
        .expect("poll");
    let dom_queries = polled["dom_queries"].as_array().expect("dom_queries");
    assert_eq!(dom_queries.len(), 1);
    let eval_id = dom_queries[0]["eval_id"].as_u64().expect("eval_id");
    broker
        .bridge_eval_result(
            &page_id,
            BridgeEvalResultPayload {
                token,
                eval_id,
                result: Some(serde_json::json!({"tag": "div", "styles": {"display": "flex"}})),
                exception: None,
            },
        )
        .expect("eval result");

    let res = task.await.expect("join").expect("dom.styles result");
    assert_eq!(res["styles"]["display"], serde_json::json!("flex"));

    // Also test refresh_page_snapshot over http_poll + pending drain on WS upgrade
    let b2 = broker.clone();
    let pid2 = page_id.clone();
    let refresh_task = tokio::spawn(async move {
        b2.refresh_page_snapshot(&pid2, Some("elements".to_string()), Some(2000))
            .await
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let polled2 = broker
        .bridge_poll_commands(
            &page_id,
            BridgeEvalPollPayload {
                token: broker.get_page(&page_id).unwrap().bridge_token,
            },
        )
        .expect("poll2");
    let snap_reqs = polled2["snapshot_requests"]
        .as_array()
        .expect("snapshot_requests");
    assert_eq!(snap_reqs.len(), 1);
    let req_id = snap_reqs[0]["request_id"].as_str().unwrap().to_string();
    let tok2 = broker.get_page(&page_id).unwrap().bridge_token;
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: tok2.clone(),
                scope: Some("elements".to_string()),
                request_id: Some(req_id),
                dom_version: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
    let refreshed = refresh_task.await.unwrap().unwrap();
    assert_eq!(
        refreshed["capture_window"]["dom_version"],
        serde_json::json!(5)
    );

    // Session-level request_snapshot_refresh also works over http_poll fallback
    let session = broker.open_session(&page_id).unwrap();
    broker
        .request_snapshot_refresh(&session.session_id, Some("network".to_string()))
        .expect("http_poll session refresh should queue snapshot");
    let polled3 = broker
        .bridge_poll_commands(
            &page_id,
            BridgeEvalPollPayload {
                token: tok2.clone(),
            },
        )
        .expect("poll3");
    assert_eq!(polled3["snapshot_requests"].as_array().unwrap().len(), 1);
    assert_eq!(
        polled3["snapshot_requests"][0]["scope"],
        serde_json::json!("network")
    );

    // Queue a dom_query & snapshot_request while in http_poll then attach WS to exercise drain helpers
    let _ = broker
        .bridge_poll_commands(
            &page_id,
            BridgeEvalPollPayload {
                token: tok2.clone(),
            },
        )
        .unwrap();
    let (ws_tx, mut ws_rx) = mpsc::channel(16);
    broker
        .snapshot_pending
        .write()
        .entry(page_id.clone())
        .or_default()
        .push((Some("full".to_string()), None));
    broker
        .dom_query_pending
        .write()
        .entry(page_id.clone())
        .or_default()
        .push(BridgeDomQueryCommand {
            eval_id: 99,
            action: "query".to_string(),
            selector: Some("div".to_string()),
            node_id: None,
            text: None,
            limit: None,
            include_rect: false,
            include_attrs: true,
            outer_html: false,
            max_chars: None,
            props: Vec::new(),
            all_styles: false,
        });
    broker.bridge_ws_attach(&page_id, &tok2, ws_tx).unwrap();
    let mut saw_dom = false;
    let mut saw_snap = false;
    while let Ok(msg) = ws_rx.try_recv() {
        match msg {
            BridgeServerMessage::DomQuery { .. } => saw_dom = true,
            BridgeServerMessage::SnapshotRequest { .. } => saw_snap = true,
            _ => {}
        }
    }
    assert!(saw_dom && saw_snap);
}

#[test]
fn test_cookie_expression_rejects_injection_and_preserves_raw_json_value() {
    let expr = storage_set_expression(
        "cookies",
        "prefs",
        r#"{"theme":"dark"}"#,
        Some("/app"),
        Some(".example.test"),
    )
    .expect("valid cookie");
    assert!(
        !expr.contains("encodeURIComponent"),
        "should not double-encode cookie value"
    );
    assert!(expr.contains("path=/app; domain=.example.test"));
    assert!(storage_set_expression("cookies", "bad;key", "1", None, None).is_err());
    assert!(storage_set_expression("cookies", "ok", "bad;val", None, None).is_err());
    let del = storage_delete_expression("cookies", "prefs", Some("/app"), Some(".example.test"))
        .expect("valid delete");
    assert!(del.contains("path=/app; expires=Thu, 01 Jan 1970 00:00:00 GMT; domain=.example.test"));
}

#[tokio::test]
async fn test_queue_drain_requeue_snapshot_command_and_network_local_id_merge() {
    let broker = Arc::new(BrowserDebugBroker::new());
    let (page_id, token) = broker.register_page_candidate(input("https://drain.test/"));
    broker
        .bridge_hello(
            &page_id,
            BridgeHelloPayload {
                token: token.clone(),
                tab_id: Some("tab-drain".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

    // Queue multiple evals & overlays before WS attach -> all drained on attach
    let _ = broker.queue_eval(&page_id, "1".to_string()).unwrap();
    let _ = broker.queue_eval(&page_id, "2".to_string()).unwrap();
    broker
        .queue_overlay(&page_id, BridgeOverlayCommand::HideHighlight)
        .unwrap();

    // Attach closed receiver -> triggers re-queue branch
    let (closed_tx, closed_rx) = mpsc::channel(1);
    drop(closed_rx);
    broker
        .bridge_ws_attach(&page_id, &token, closed_tx)
        .unwrap();

    // Now attach live receiver -> all queued commands arrive
    let (live_tx, mut live_rx) = mpsc::channel(16);
    broker.bridge_ws_attach(&page_id, &token, live_tx).unwrap();
    let mut got_evals = 0;
    let mut got_overlays = 0;
    while let Ok(msg) = live_rx.try_recv() {
        match msg {
            BridgeServerMessage::Eval { .. } => got_evals += 1,
            BridgeServerMessage::Overlay { .. } => got_overlays += 1,
            _ => {}
        }
    }
    assert_eq!(got_evals, 2);
    assert_eq!(got_overlays, 1);

    // dom.snapshot timeout falls back to cached snapshot with stale=true
    let snap_stale = broker
        .command_for_page(
            &page_id,
            "dom.snapshot",
            serde_json::json!({"timeout_ms": 120}),
            None,
        )
        .await
        .unwrap();
    assert_eq!(snap_stale["stale"], serde_json::json!(true));

    // Console message dedup without msg_id + local_req_id update merge
    broker
        .bridge_console(
            &page_id,
            BridgeConsolePayload {
                token: token.clone(),
                level: Some("warn".to_string()),
                text: "dup".to_string(),
                at_ms: Some(555),
                ..Default::default()
            },
        )
        .unwrap();
    broker
        .bridge_console(
            &page_id,
            BridgeConsolePayload {
                token: token.clone(),
                level: Some("warn".to_string()),
                text: "dup".to_string(),
                at_ms: Some(555),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(broker.get_page(&page_id).unwrap().console_messages.len(), 1);

    // local_req_id update merges duration/size/error_text cleanly
    broker
        .bridge_network(
            &page_id,
            BridgeNetworkPayload {
                token: token.clone(),
                event: NetworkEventInput {
                    url: "https://api.other.test/x".to_string(),
                    method: Some("GET".to_string()),
                    status: Some(0),
                    local_req_id: Some("loc-u1".to_string()),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    broker
        .bridge_network(
            &page_id,
            BridgeNetworkPayload {
                token,
                event: NetworkEventInput {
                    url: "https://api.other.test/x".to_string(),
                    method: Some("GET".to_string()),
                    status: Some(200),
                    local_req_id: Some("loc-u1".to_string()),
                    duration_ms: Some(33),
                    size_bytes: Some(512),
                    error_text: Some("recovered".to_string()),
                    ..Default::default()
                },
            },
        )
        .unwrap();
    let page = broker.get_page(&page_id).unwrap();
    assert_eq!(page.network_events.len(), 1);
    assert_eq!(page.network_events[0].duration_ms, Some(33));
    assert_eq!(page.network_events[0].size_bytes, Some(512));
    assert_eq!(
        page.network_events[0].error_text.as_deref(),
        Some("recovered")
    );
}
