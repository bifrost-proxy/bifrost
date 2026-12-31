use std::collections::HashSet;
use std::time::Duration;

use clap::Parser;
use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::cli::{Cli, Commands, DevtoolsFormat, DevtoolsInvocation};

use super::client_api::{
    DevtoolsApiClient, DevtoolsCliError, EXIT_ERR, EXIT_OK, EXIT_TIMEOUT, EXIT_USAGE,
};
use super::execute_devtools_command;
use super::format::{
    find_dom_subtree, format_duration_brief, is_sensitive_storage_key, mask_storage_value,
    normalize_storage_area, parse_duration_ms, parse_since_ms, render_dom_tree, status_matches,
    truncate_str, DomTreeRenderOptions,
};
use super::rules::{
    build_devtools_rule_line, check_url_matches_devtools, remove_devtools_rule_content,
    upsert_devtools_rule_content, DevtoolsRuleSummary,
};
use super::watch::{event_matches_watch_filter, run_cdp_call, run_watch_session, WatchFilter};

fn parse_dt(args: &[&str]) -> DevtoolsInvocation {
    let mut full = vec!["bifrost", "devtools"];
    full.extend_from_slice(args);
    let cli = Cli::try_parse_from(full).expect("parse devtools args");
    match cli.command {
        Some(Commands::Devtools(inv)) => *inv,
        _ => panic!("expected devtools command"),
    }
}

fn sample_page(page_id: &str, tab_id: &str, url: &str) -> Value {
    json!({
        "page_id": page_id,
        "tab_id": tab_id,
        "title": "Demo App",
        "url": url,
        "origin": "https://demo.test",
        "adapter": "page_bridge",
        "fidelity": "fallback",
        "state": "discoverable",
        "mode": "control",
        "traffic_ids": ["tr-doc-1"],
        "last_seen_at_ms": 1_800_000_000_000u64,
        "capabilities": {
            "console_subscribe": "supported",
            "dom_snapshot": "supported",
            "runtime_evaluate": "supported",
            "network_observe": "partial",
            "debugger_breakpoints": "unsupported",
            "page_screenshot": "unsupported",
            "input_dispatch": "unsupported"
        }
    })
}

fn sample_dom_tree() -> Value {
    json!({
        "nodeId": 1,
        "nodeType": 9,
        "nodeName": "#document",
        "localName": "",
        "children": [{
            "nodeId": 2,
            "nodeType": 1,
            "nodeName": "HTML",
            "localName": "html",
            "attributes": ["lang", "en"],
            "children": [{
                "nodeId": 3,
                "nodeType": 1,
                "nodeName": "BODY",
                "localName": "body",
                "attributes": ["class", "app main-layout"],
                "children": [
                    {
                        "nodeId": 4,
                        "nodeType": 8,
                        "nodeName": "#comment",
                        "nodeValue": "ignored comment"
                    },
                    {
                        "nodeId": 5,
                        "nodeType": 1,
                        "nodeName": "DIV",
                        "localName": "div",
                        "attributes": ["id", "root", "data-long", "abcdefghijklmnopqrstuvwxyz0123456789"],
                        "children": [
                            {
                                "nodeId": 6,
                                "nodeType": 3,
                                "nodeName": "#text",
                                "nodeValue": "   "
                            },
                            {
                                "nodeId": 7,
                                "nodeType": 3,
                                "nodeName": "#text",
                                "nodeValue": "Hello Agent"
                            },
                            {
                                "nodeId": 8,
                                "nodeType": 1,
                                "nodeName": "BUTTON",
                                "localName": "button",
                                "attributes": ["class", "primary cta"],
                                "children": []
                            }
                        ]
                    }
                ]
            }]
        }]
    })
}

fn sample_snapshot(page_id: &str) -> Value {
    json!({
        "page": sample_page(page_id, "tab-1", "https://demo.test/home"),
        "scope": "full",
        "snapshot_at_ms": 1_800_000_000_000u64,
        "dom_updated_at_ms": 1_800_000_000_000u64,
        "dom_snapshot": "<html><body><div id=\"root\">Hello Agent</div></body></html>",
        "dom_tree": sample_dom_tree(),
        "console": [
            { "level": "log", "text": "boot ok", "at_ms": 1_800_000_000_000u64, "args": [{"type": "string", "value": "boot ok"}], "raw": "boot ok" },
            { "level": "warn", "text": "slow api", "at_ms": 1_800_000_000_100u64 },
            { "level": "error", "text": "TypeError: failed to load", "at_ms": 1_800_000_000_200u64 }
        ],
        "network": [
            {
                "url": "https://demo.test/api/users",
                "method": "GET",
                "status": 200,
                "resource_type": "fetch",
                "at_ms": 1_800_000_000_050u64,
                "from_cache": false,
                "client_req_id": "cid-ok"
            },
            {
                "url": "https://demo.test/api/checkout",
                "method": "POST",
                "status": 500,
                "resource_type": "fetch",
                "at_ms": 1_800_000_000_250u64,
                "from_cache": false,
                "client_req_id": "cid-500"
            },
            {
                "url": "https://cdn.test/app.js",
                "method": "GET",
                "status": 200,
                "resource_type": "script",
                "at_ms": 1_800_000_000_300u64,
                "from_cache": true
            }
        ],
        "storage": {
            "cookies": [["session_id", "secret-cookie-value-123456"]],
            "local_storage": [
                ["theme", "dark"],
                ["auth_token", "eyJhbGciOiJIUzI1NiJ9.payload.sig"]
            ],
            "session_storage": [["draft_step", "2"]]
        }
    })
}

#[test]
fn format_and_parsing_helpers_cover_bounds_and_redaction() {
    assert_eq!(parse_duration_ms("500ms", 10_000).unwrap(), 500);
    assert_eq!(parse_duration_ms("5s", 10_000).unwrap(), 5_000);
    assert_eq!(parse_duration_ms("2m", 200_000).unwrap(), 120_000);
    assert_eq!(parse_duration_ms("1h", 4_000_000).unwrap(), 3_600_000);
    assert_eq!(parse_duration_ms("3", 10_000).unwrap(), 3_000);
    assert!(parse_duration_ms("", 10_000).is_err());
    assert!(parse_duration_ms("0s", 10_000).is_err());
    assert!(parse_duration_ms("20s", 10_000).is_err());
    assert!(parse_duration_ms("abc", 10_000).is_err());

    assert_eq!(parse_since_ms("1700000000000").unwrap(), 1_700_000_000_000);
    assert_eq!(parse_since_ms("1700000000").unwrap(), 1_700_000_000_000);
    assert!(parse_since_ms("60").unwrap() > 0);
    assert!(parse_since_ms("5m").unwrap() > 0);
    assert!(parse_since_ms("").is_err());

    assert!(status_matches(Some(201), "2xx"));
    assert!(status_matches(Some(301), "3xx"));
    assert!(status_matches(Some(404), "4xx"));
    assert!(status_matches(Some(503), "5xx"));
    assert!(status_matches(Some(0), "failed"));
    assert!(status_matches(None, "error"));
    assert!(status_matches(Some(418), "418"));
    assert!(!status_matches(Some(200), "5xx"));
    assert!(status_matches(Some(200), ""));

    assert_eq!(normalize_storage_area("cookies").unwrap(), "cookies");
    assert_eq!(normalize_storage_area("local").unwrap(), "local_storage");
    assert_eq!(
        normalize_storage_area("session").unwrap(),
        "session_storage"
    );
    assert_eq!(normalize_storage_area("all").unwrap(), "all");
    assert!(normalize_storage_area("indexeddb").is_err());

    assert!(is_sensitive_storage_key("cookies", "any_key"));
    assert!(is_sensitive_storage_key("local_storage", "auth_token"));
    assert!(is_sensitive_storage_key("session_storage", "JWT_ACCESS"));
    assert!(!is_sensitive_storage_key("local_storage", "theme"));

    assert_eq!(mask_storage_value("short"), "<redacted len=5>");
    assert_eq!(
        mask_storage_value("abcdefghij"),
        "abc...ij <redacted len=10>"
    );

    assert_eq!(truncate_str("hello", 10), ("hello".to_string(), false));
    assert_eq!(
        truncate_str("hello world", 5),
        ("hello...".to_string(), true)
    );

    assert_eq!(format_duration_brief(Duration::from_millis(250)), "250ms");
    assert_eq!(format_duration_brief(Duration::from_millis(1500)), "1.5s");
}

#[test]
fn dom_tree_rendering_and_selector_search() {
    let root = sample_dom_tree();
    let html_root = find_dom_subtree(&root, None, None).unwrap();
    assert_eq!(html_root["localName"], "html");

    let by_id = find_dom_subtree(&root, Some(8), None).unwrap();
    assert_eq!(by_id["localName"], "button");

    let by_hash = find_dom_subtree(&root, None, Some("#root")).unwrap();
    assert_eq!(by_hash["nodeId"], 5);

    let by_cls = find_dom_subtree(&root, None, Some(".primary")).unwrap();
    assert_eq!(by_cls["nodeId"], 8);

    let by_tag_cls = find_dom_subtree(&root, None, Some("button.cta")).unwrap();
    assert_eq!(by_tag_cls["nodeId"], 8);

    let by_tag_id = find_dom_subtree(&root, None, Some("div#root")).unwrap();
    assert_eq!(by_tag_id["nodeId"], 5);

    let by_tag = find_dom_subtree(&root, None, Some("body")).unwrap();
    assert_eq!(by_tag["nodeId"], 3);

    let full = render_dom_tree(
        html_root,
        &DomTreeRenderOptions {
            max_depth: 5,
            max_nodes: 50,
            max_attr_chars: 12,
            include_text: true,
        },
    );
    assert!(!full.truncated);
    assert!(full.lines.iter().any(|l| l.contains("Hello Agent")));
    assert!(full.lines.iter().any(|l| l.contains("abcdefghijkl...")));

    let bounded = render_dom_tree(
        html_root,
        &DomTreeRenderOptions {
            max_depth: 1,
            max_nodes: 50,
            max_attr_chars: 80,
            include_text: false,
        },
    );
    assert!(bounded.truncated);
    assert!(bounded.lines.iter().any(|l| l.contains("children)")));
}

#[test]
fn rules_helpers_build_upsert_remove_and_match() {
    assert_eq!(
        build_devtools_rule_line("*.demo.test", None, &[]).unwrap(),
        "*.demo.test devtools://"
    );
    assert_eq!(
        build_devtools_rule_line(
            "*.demo.test",
            Some("read"),
            &["^document\\.title$".to_string(), "^location\\.href$".to_string()],
        )
        .unwrap(),
        "*.demo.test devtools://mode=read,evaluate_allowlist=[^document\\.title$|^location\\.href$]"
    );
    assert!(build_devtools_rule_line("", None, &[]).is_err());
    assert!(build_devtools_rule_line("a.test", Some("bad"), &[]).is_err());

    let c1 = upsert_devtools_rule_content("", "*.demo.test", "*.demo.test devtools://");
    assert_eq!(c1, "*.demo.test devtools://\n");
    let c2 = upsert_devtools_rule_content(&c1, "*.demo.test", "*.demo.test devtools://mode=read");
    assert_eq!(c2, "*.demo.test devtools://mode=read\n");
    let c3 = upsert_devtools_rule_content(&c2, "api.test", "api.test devtools://");
    assert_eq!(
        c3,
        "*.demo.test devtools://mode=read\napi.test devtools://\n"
    );

    let (c4, removed) = remove_devtools_rule_content(&c3, "*.demo.test");
    assert_eq!(removed, 1);
    assert_eq!(c4, "api.test devtools://\n");

    let summaries = vec![DevtoolsRuleSummary {
        rule_name: "devtools-cli".to_string(),
        enabled: true,
        lines: vec!["*.demo.test devtools://".to_string()],
        content: "*.demo.test devtools://\n".to_string(),
    }];
    let check_hit = check_url_matches_devtools(&summaries, "https://app.demo.test/page");
    assert_eq!(check_hit["will_inject"], true);
    let check_miss = check_url_matches_devtools(&summaries, "https://other.invalid/page");
    assert_eq!(check_miss["will_inject"], false);
    let deny_rules = vec![DevtoolsRuleSummary {
        rule_name: "deny-rule".to_string(),
        enabled: true,
        lines: vec!["*.deny.test devtools://deny=yes".to_string()],
        content: "*.deny.test devtools://deny=yes\n*.off.test devtools://inject=off\n".to_string(),
    }];
    assert_eq!(
        check_url_matches_devtools(&deny_rules, "https://a.deny.test/")["will_inject"],
        false
    );
    assert_eq!(
        check_url_matches_devtools(&deny_rules, "https://a.off.test/")["will_inject"],
        false
    );
}

#[test]
fn watch_filter_matches_expected_events() {
    let mut allowed = HashSet::new();
    allowed.insert("console".to_string());
    allowed.insert("network".to_string());
    let filter = WatchFilter {
        allowed_types: allowed,
        console_levels: vec!["error".to_string()],
        console_contains: Some("boom".to_string()),
        network_url: Some("/api/".to_string()),
        network_method: Some("POST".to_string()),
        network_status: Some("5xx".to_string()),
        resolve_traffic: false,
        duration: Duration::from_secs(1),
        max_events: 10,
    };

    assert!(event_matches_watch_filter(
        &json!({"type": "console", "message": {"level": "error", "text": "boom 500"}}),
        &filter
    ));
    assert!(!event_matches_watch_filter(
        &json!({"type": "console", "message": {"level": "log", "text": "boom 500"}}),
        &filter
    ));
    assert!(!event_matches_watch_filter(
        &json!({"type": "console", "message": {"level": "error", "text": "ok"}}),
        &filter
    ));
    assert!(event_matches_watch_filter(
        &json!({"type": "network", "event": {"url": "https://a.test/api/x", "method": "POST", "status": 502}}),
        &filter
    ));
    assert!(!event_matches_watch_filter(
        &json!({"type": "network", "event": {"url": "https://a.test/api/x", "method": "GET", "status": 502}}),
        &filter
    ));
    assert!(!event_matches_watch_filter(
        &json!({"type": "snapshot", "snapshot": {}}),
        &filter
    ));
}

#[test]
fn error_envelope_and_alias_parsing() {
    let err = DevtoolsCliError::new("AMBIGUOUS_PAGE", "2 pages")
        .retryable(true)
        .with_hint("pass --page")
        .with_candidates(json!([{"page_id": "pg_1"}]));
    let env = err.to_json_envelope();
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "AMBIGUOUS_PAGE");
    assert_eq!(env["error"]["retryable"], true);

    let cli = Cli::try_parse_from(["bifrost", "dt", "status", "--format", "json"]).unwrap();
    assert!(matches!(cli.command, Some(Commands::Devtools(_))));
}

#[test]
fn wiremock_covers_full_devtools_cli_suite() {
    crate::run_with_large_stack(check_devtools_cli_suite);
}

fn check_devtools_cli_suite() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "online_pages": 1,
                "attached_pages": 0,
                "candidate_pages": 0,
                "stale_pages": 0,
                "denied_pages": 0,
                "connected_bridges": 1,
                "active_sessions": 0,
                "evaluate_audit_count": 2,
                "evaluate_audit_capacity": 1000
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "pages": [sample_page("pg_demo1234", "tab-1", "https://demo.test/home")],
                "summaries": [{
                    "page_id": "pg_demo1234",
                    "summary": {
                        "console_count": 3,
                        "console_error_count": 1,
                        "console_warn_count": 1,
                        "network_count": 3,
                        "network_error_count": 1,
                        "has_dom": true,
                        "dom_updated_at_ms": 1_800_000_000_000u64,
                        "cookies_count": 1,
                        "local_storage_count": 2,
                        "session_storage_count": 1,
                        "bridge_connected": true
                    }
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages/pg_demo1234"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "page": sample_page("pg_demo1234", "tab-1", "https://demo.test/home"),
                "summary": {
                    "console_count": 3,
                    "console_error_count": 1,
                    "console_warn_count": 1,
                    "network_count": 3,
                    "network_error_count": 1,
                    "has_dom": true,
                    "dom_updated_at_ms": 1_800_000_000_000u64,
                    "cookies_count": 1,
                    "local_storage_count": 2,
                    "session_storage_count": 1,
                    "bridge_connected": true
                },
                "migrated_from": null
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages/pg_demo1234/snapshot"))
            .respond_with(ResponseTemplate::new(200).set_body_json(sample_snapshot("pg_demo1234")))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/_bifrost/api/devtools/pages/pg_demo1234/commands"))
            .respond_with(|req: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                match body["command"].as_str().unwrap_or("") {
                    "dom.query" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {
                            "selector": body["params"]["selector"],
                            "total": 1,
                            "returned": 1,
                            "truncated": false,
                            "nodes": [{
                                "node_id": 8,
                                "tag": "button",
                                "id": "pay-btn",
                                "text": "Pay Now",
                                "visible": true,
                                "rect": {"x": 10, "y": 20, "width": 100, "height": 40}
                            }]
                        }
                    })),
                    "dom.get" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {
                            "node_id": 8,
                            "tag": "button",
                            "text": "Pay Now",
                            "outer_html": "<button id=\"pay-btn\">Pay Now</button>",
                            "outer_html_truncated": false
                        }
                    })),
                    "dom.styles" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {
                            "node_id": 8,
                            "tag": "button",
                            "rect": {"x": 10, "y": 20, "width": 100, "height": 40},
                            "styles": {"display": "inline-block", "color": "rgb(0, 0, 0)"}
                        }
                    })),
                    "dom.highlight" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {"highlighted": true, "node_id": 8}
                    })),
                    "dom.hide_highlight" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {"hidden": true}
                    })),
                    "dom.inspect" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {"inspecting": true}
                    })),
                    "storage.set" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {"updated": true, "area": body["params"]["area"], "key": body["params"]["key"]}
                    })),
                    "storage.delete" => ResponseTemplate::new(200).set_body_json(json!({
                        "ok": true,
                        "result": {"deleted": true, "area": body["params"]["area"], "key": body["params"]["key"]}
                    })),
                    "runtime.evaluate" => {
                        let expr = body["params"]["expression"].as_str().unwrap_or("");
                        if expr.contains("throw") {
                            ResponseTemplate::new(200).set_body_json(json!({
                                "ok": true,
                                "result": {"type": "undefined", "description": "undefined", "exception": "Error: boom"}
                            }))
                        } else {
                            ResponseTemplate::new(200).set_body_json(json!({
                                "ok": true,
                                "result": {"type": "object", "description": "{\"ok\":true}"}
                            }))
                        }
                    }
                    _ => ResponseTemplate::new(400).set_body_json(json!({"error": "unsupported"})),
                }
            })
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/network/traffic/cid-500"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "traffic_id": "tr-500"
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/traffic/tr-500"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "tr-500",
                "status": 500,
                "duration_ms": 123,
                "request_size": 12,
                "response_size": 34,
                "matched_rules": []
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/traffic/tr-500/request-body"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": "{\"item\":1}"
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/traffic/tr-500/response-body"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": "{\"error\":\"server_fail\"}"
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/_bifrost/api/traffic/tr-500/replay"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": 200,
                "duration_ms": 42
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/audit/evaluate"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "ts_unix_ms": 1_800_000_000_000u64,
                    "target_page_id": "pg_demo1234",
                    "caller_client_id": "cli:1",
                    "expression_preview": "document.title",
                    "rejected_by_allowlist": false
                },
                {
                    "ts_unix_ms": 1_800_000_000_100u64,
                    "target_page_id": "pg_demo1234",
                    "caller_client_id": "cli:2",
                    "expression_preview": "fetch('/secret')",
                    "rejected_by_allowlist": true
                }
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/cdp/json/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {
                    "id": "pg_demo1234",
                    "type": "page",
                    "title": "Demo App",
                    "url": "https://demo.test/home",
                    "webSocketDebuggerUrl": "ws://127.0.0.1:9900/_bifrost/api/devtools/cdp/pg_demo1234"
                }
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/rules"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"name": "devtools-cli", "enabled": true}
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/rules/devtools-cli"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "name": "devtools-cli",
                "enabled": true,
                "content": "*.demo.test devtools://\n"
            })))
            .mount(&server)
            .await;

        Mock::given(method("PUT"))
            .and(path("/_bifrost/api/rules/devtools-cli"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/config/tls"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "enable_tls_interception": true
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/_bifrost/api/devtools/wait"))
            .respond_with(|req: &wiremock::Request| {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                if body["contains"].as_str() == Some("never-appears") {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "matched": false,
                        "kind": body["kind"],
                        "waited_ms": 100
                    }))
                } else {
                    ResponseTemplate::new(200).set_body_json(json!({
                        "matched": true,
                        "kind": body["kind"],
                        "waited_ms": 15,
                        "event": {"node_id": 8, "client_req_id": "cid-500", "text": "matched"}
                    }))
                }
            })
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages/pg_missing"))
            .and(query_param("scope", "full"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "page not found"})))
            .mount(&server)
            .await;

        server
    });

    let client = DevtoolsApiClient::with_base_url(server.uri(), Duration::from_secs(5));
    let tmp = tempfile::tempdir().unwrap();

    for args in [
        vec!["status"],
        vec!["status", "--format", "json"],
        vec!["doctor", "--target-url", "https://app.demo.test/home"],
        vec![
            "doctor",
            "--target-url",
            "https://app.demo.test/home",
            "--format",
            "json",
        ],
        vec!["pages"],
        vec!["pages", "--all", "--format", "json"],
        vec!["pages", "--format", "ndjson"],
        vec!["page"],
        vec!["page", "pg_demo1234", "--format", "json"],
        vec!["rules", "list"],
        vec!["rules", "list", "--format", "json"],
        vec!["rules", "check", "https://app.demo.test/a"],
        vec![
            "rules",
            "check",
            "https://app.demo.test/a",
            "--format",
            "json",
        ],
        vec!["rules", "enable", "*.demo.test", "--mode", "control"],
        vec!["rules", "disable", "*.demo.test", "--format", "json"],
        vec!["diagnose", "--since", "1000", "--with-traffic-errors"],
        vec![
            "diagnose",
            "--since",
            "1000",
            "--with-traffic-errors",
            "--format",
            "json",
        ],
        vec!["snapshot", "--scope", "full"],
        vec!["dom", "tree", "--include-text"],
        vec!["dom", "tree", "--selector", "#root", "--format", "json"],
        vec!["dom", "query", "button.primary", "--include-rect"],
        vec!["dom", "query", "button.primary", "--format", "json"],
        vec!["dom", "get", "8", "--outer-html"],
        vec!["dom", "get", "#pay-btn", "--format", "json"],
        vec!["dom", "html", "--max-chars", "500"],
        vec!["dom", "html", "--selector", "#pay-btn", "--format", "json"],
        vec!["dom", "styles", "8", "--props", "display,color"],
        vec!["dom", "styles", "#pay-btn", "--format", "json"],
        vec!["dom", "highlight", "8"],
        vec!["dom", "highlight", "#pay-btn", "--format", "json"],
        vec!["dom", "hide-highlight"],
        vec!["dom", "inspect"],
        vec!["dom", "inspect", "--wait", "--format", "json"],
        vec!["console", "list", "--level", "error,warn"],
        vec!["console", "list", "--limit", "1", "--format", "json"],
        vec!["console", "list", "--format", "ndjson"],
        vec!["console", "errors"],
        vec!["network", "list", "--status", "5xx", "--only-mapped"],
        vec!["network", "list", "--format", "json"],
        vec!["network", "list", "--format", "ndjson"],
        vec![
            "network",
            "get",
            "cid-500",
            "--with-traffic",
            "--include-req-body",
            "--include-res-body",
        ],
        vec!["network", "get", "2", "--with-traffic", "--format", "json"],
        vec![
            "network", "replay", "cid-500", "--header", "X-Test:1", "--method", "POST",
        ],
        vec!["storage", "list"],
        vec!["storage", "list", "--show-values", "--format", "json"],
        vec!["storage", "list", "--redact"],
        vec!["storage", "list", "--contains", "nomatch-xyz"],
        vec![
            "storage",
            "get",
            "--area",
            "local",
            "auth_token",
            "--redact",
        ],
        vec!["storage", "list", "--format", "ndjson"],
        vec!["storage", "get", "--area", "local", "auth_token"],
        vec![
            "storage",
            "get",
            "--area",
            "local",
            "auth_token",
            "--show-values",
            "--format",
            "json",
        ],
        vec!["storage", "set", "--area", "local", "theme", "light"],
        vec!["storage", "delete", "--area", "local", "theme"],
        vec!["eval", "({ok: true})", "--json"],
        vec!["eval", "({ok: true})", "--json", "--format", "json"],
        vec!["audit"],
        vec!["audit", "--rejected-only", "--format", "json"],
        vec!["audit", "--format", "ndjson"],
        vec!["wait", "page", "--format", "json"],
        vec!["wait", "console", "--level", "error"],
        vec![
            "wait",
            "network",
            "--status",
            "5xx",
            "--with-traffic",
            "--format",
            "json",
        ],
        vec![
            "wait",
            "dom",
            "--selector",
            "#pay-btn",
            "--state",
            "visible",
            "--format",
            "json",
        ],
        vec!["cdp", "list"],
        vec!["cdp", "list", "--format", "json"],
    ] {
        let code = execute_devtools_command(&client, parse_dt(&args), 3_000);
        assert_eq!(code, EXIT_OK, "expected EXIT_OK for args {args:?}");
    }

    // Snapshot & HTML file output + eval from file
    let snap_file = tmp.path().join("snap.json");
    let html_file = tmp.path().join("page.html");
    let js_file = tmp.path().join("script.js");
    std::fs::write(&js_file, "({ok: true})").unwrap();

    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["snapshot", "--output", snap_file.to_str().unwrap()]),
            3_000
        ),
        EXIT_OK
    );
    assert!(snap_file.exists());

    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["dom", "html", "--output", html_file.to_str().unwrap()]),
            3_000
        ),
        EXIT_OK
    );
    assert!(html_file.exists());

    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["eval", "--file", js_file.to_str().unwrap(), "--json"]),
            3_000
        ),
        EXIT_OK
    );

    // JS exception returns EXIT_ERR
    assert_eq!(
        execute_devtools_command(&client, parse_dt(&["eval", "throw new Error('x')"]), 3_000),
        EXIT_ERR
    );

    // Timeout returns EXIT_TIMEOUT (124)
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&[
                "wait",
                "console",
                "--contains",
                "never-appears",
                "--format",
                "json"
            ]),
            3_000
        ),
        EXIT_TIMEOUT
    );

    // Usage errors return EXIT_USAGE (2)
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["storage", "get", "--area", "all", "k"]),
            3_000
        ),
        EXIT_USAGE
    );
    assert_eq!(
        execute_devtools_command(&client, parse_dt(&["eval"]), 3_000),
        EXIT_USAGE
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["cdp", "call", "Runtime.evaluate", "--params", "{bad"]),
            3_000
        ),
        EXIT_USAGE
    );
}

#[test]
fn websocket_watch_and_cdp_call_work_against_local_ws_server() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (addr, server_handle) = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.peek(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    if head.starts_with("POST /_bifrost/api/devtools/sessions") {
                        let mut s = stream;
                        let mut req_buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        for _ in 0..8 {
                            let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(50),
                                tokio::io::AsyncReadExt::read(&mut s, &mut chunk),
                            )
                            .await
                            else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req_buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                                let cl = hdrs
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if req_buf.len() >= pos + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let body = r#"{"session_id":"bdt_test_ws"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await;
                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut s).await;
                    } else if head.starts_with("DELETE /_bifrost/api/devtools/sessions/") {
                        let mut s = stream;
                        let mut req_buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        for _ in 0..8 {
                            let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(50),
                                tokio::io::AsyncReadExt::read(&mut s, &mut chunk),
                            )
                            .await
                            else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req_buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                                let cl = hdrs
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if req_buf.len() >= pos + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let body = r#"{"ok":true,"closed":true}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await;
                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut s).await;
                    } else if head.contains("/ws") || head.contains("/cdp/") {
                        let is_cdp = head.contains("/cdp/");
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                            if is_cdp {
                                if let Some(Ok(Message::Text(req_txt))) = ws.next().await {
                                    let req: Value =
                                        serde_json::from_str(&req_txt).unwrap_or(Value::Null);
                                    let resp = json!({
                                        "id": req["id"],
                                        "result": {"browser": "Bifrost Test CDP"}
                                    });
                                    let _ = ws.send(Message::Text(resp.to_string().into())).await;
                                }
                            } else {
                                let _ = ws
                                    .send(Message::Text(
                                        json!({
                                            "type": "console",
                                            "message": {"level": "error", "text": "live error", "at_ms": 1}
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                                let _ = ws.close(None).await;
                            }
                        }
                    }
                });
            }
        });
        (addr, handle)
    });

    let client = DevtoolsApiClient::with_base_url(format!("http://{addr}"), Duration::from_secs(3));
    let mut allowed = HashSet::new();
    allowed.insert("console".to_string());
    let filter = WatchFilter {
        allowed_types: allowed,
        console_levels: vec!["error".to_string()],
        console_contains: None,
        network_url: None,
        network_method: None,
        network_status: None,
        resolve_traffic: false,
        duration: Duration::from_secs(2),
        max_events: 1,
    };
    let count = run_watch_session(&client, "pg_1", &filter, DevtoolsFormat::Ndjson).unwrap();
    assert_eq!(count, 1);

    // Spawn a second tiny listener specifically for CDP call so accept count is deterministic
    let cdp_addr = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                    if let Some(Ok(Message::Text(req_txt))) = ws.next().await {
                        let req: Value = serde_json::from_str(&req_txt).unwrap_or(Value::Null);
                        let resp = json!({
                            "id": req["id"],
                            "result": {"browser": "Bifrost Test CDP"}
                        });
                        let _ = ws.send(Message::Text(resp.to_string().into())).await;
                    }
                }
            }
        });
        addr
    });
    let cdp_client =
        DevtoolsApiClient::with_base_url(format!("http://{cdp_addr}"), Duration::from_secs(3));
    let cdp_res = run_cdp_call(
        &cdp_client,
        "pg_1",
        "Browser.getVersion",
        json!({}),
        Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(cdp_res["browser"], "Bifrost Test CDP");
    server_handle.abort();
}

#[test]
fn client_api_error_classification_and_url_helpers() {
    let local = DevtoolsApiClient::new(9900, Duration::from_secs(2));
    assert!(local.url("/devtools/status").contains("127.0.0.1:9900"));
    assert!(local.ws_url("/devtools/cdp/p1").starts_with("ws://"));

    let mut https_client =
        DevtoolsApiClient::with_base_url("https://remote.test/", Duration::from_secs(2));
    https_client.bearer_token_override = Some("tok-123".to_string());
    assert_eq!(
        https_client.url("devtools/status"),
        "https://remote.test/_bifrost/api/devtools/status"
    );
    assert_eq!(
        https_client.ws_url("/devtools/cdp/p1"),
        "wss://remote.test/_bifrost/api/devtools/cdp/p1"
    );
    assert_eq!(https_client.bearer_token().as_deref(), Some("tok-123"));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/e504"))
            .respond_with(
                ResponseTemplate::new(504).set_body_json(json!({"error": "gateway timed out"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/e401"))
            .respond_with(
                ResponseTemplate::new(401).set_body_json(json!({"message": "auth required"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/e400_allow"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"error": "evaluate not in allowlist"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/e400_disc"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(json!({"error": "page bridge websocket is not connected"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/e400_to"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(json!({"error": "evaluation timed out"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/e500"))
            .respond_with(ResponseTemplate::new(500).set_body_string("internal fail"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/bad_json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{not json"))
            .mount(&server)
            .await;
        server
    });

    let mut client = DevtoolsApiClient::with_base_url(server.uri(), Duration::from_secs(2));
    client.bearer_token_override = Some("secret".to_string());

    let e504 = client.get_json("/e504").unwrap_err();
    assert_eq!(e504.exit_code, EXIT_TIMEOUT);
    assert_eq!(e504.payload.code, "TIMEOUT");

    let e401 = client.get_json("/e401").unwrap_err();
    assert_eq!(e401.payload.code, "UNAUTHORIZED");

    let e_allow = client.get_json("/e400_allow").unwrap_err();
    assert_eq!(e_allow.payload.code, "ALLOWLIST_DENIED");

    let e_disc = client.get_json("/e400_disc").unwrap_err();
    assert_eq!(e_disc.payload.code, "BRIDGE_DISCONNECTED");
    assert!(e_disc.payload.retryable);

    let e_to = client.get_json("/e400_to").unwrap_err();
    assert_eq!(e_to.exit_code, EXIT_TIMEOUT);

    let e500 = client.get_json("/e500").unwrap_err();
    assert_eq!(e500.payload.code, "API_ERROR");
    assert!(e500.payload.retryable);

    let e_bad = client.get_json("/bad_json").unwrap_err();
    assert_eq!(e_bad.payload.code, "PARSE_ERROR");

    assert!(client.try_get_json("/bad_json").is_err());
    assert!(client.try_get_json("/e500").is_err());

    // Transport error
    let dead = DevtoolsApiClient::with_base_url("http://127.0.0.1:1", Duration::from_millis(300));
    let e_conn = dead.get_json("/devtools/status").unwrap_err();
    assert_eq!(e_conn.payload.code, "PROXY_UNREACHABLE");
    assert!(dead.try_get_json("/devtools/status").is_err());

    // print_error formatting in Text / Json / JsonPretty
    super::format::print_error(
        &DevtoolsCliError::new("AMBIGUOUS_PAGE", "2 pages")
            .with_hint("pass --page")
            .with_candidates(json!([{"page_id": "pg_1", "tab_id": "t1", "url": "https://a.test"}])),
        DevtoolsFormat::Text,
    );
    super::format::print_error(&e401, DevtoolsFormat::JsonPretty);
}

#[test]
fn empty_states_ambiguous_pages_and_error_branches_in_cli() {
    let rt = tokio::runtime::Runtime::new().unwrap();

    // Server A: empty pages, empty rules, TLS disabled, candidate page present, empty snapshots
    let empty_server = rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/status"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "online_pages": 0,
                "attached_pages": 0,
                "candidate_pages": 2,
                "stale_pages": 1,
                "denied_pages": 0,
                "connected_bridges": 0,
                "active_sessions": 0,
                "evaluate_audit_count": 0,
                "evaluate_audit_capacity": 1000
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "pages": [],
                "summaries": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/rules"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/rules/new-rule"))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": "not found"})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_bifrost/api/rules"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/config/tls"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "enable_tls_interception": false
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/audit/evaluate"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/cdp/json/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages/pg_empty/snapshot"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "page": sample_page("pg_empty", "t0", "https://empty.test"),
                "scope": "full",
                "dom_tree": null,
                "dom_snapshot": "",
                "console": [],
                "network": [],
                "storage": {"cookies": [], "local_storage": [], "session_storage": []}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_bifrost/api/devtools/pages/pg_empty/commands"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "result": {"nodes": []}
            })))
            .mount(&server)
            .await;
        server
    });

    let c_empty = DevtoolsApiClient::with_base_url(empty_server.uri(), Duration::from_secs(2));
    assert_eq!(
        execute_devtools_command(&c_empty, parse_dt(&["pages"]), 2_000),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(&c_empty, parse_dt(&["rules", "list"]), 2_000),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["rules", "check", "https://none.test/"]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["rules", "enable", "*.new.test", "--rule", "new-rule"]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["doctor", "--target-url", "https://none.test/"]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(&c_empty, parse_dt(&["audit"]), 2_000),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(&c_empty, parse_dt(&["cdp", "list"]), 2_000),
        EXIT_OK
    );
    // No online pages error
    assert_eq!(
        execute_devtools_command(&c_empty, parse_dt(&["page"]), 2_000),
        EXIT_ERR
    );
    // Empty DOM / Console / Network / Storage / Wait DOM absent & timeout
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["--page", "pg_empty", "dom", "tree"]),
            2_000
        ),
        EXIT_ERR
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&[
                "--page",
                "pg_empty",
                "console",
                "list",
                "--since",
                "5m",
                "--contains",
                "x"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&[
                "--page",
                "pg_empty",
                "network",
                "list",
                "--method",
                "POST",
                "--type",
                "fetch",
                "--match-url",
                "/x",
                "--cached",
                "false"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["--page", "pg_empty", "network", "get", "missing"]),
            2_000
        ),
        EXIT_ERR
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&[
                "--page",
                "pg_empty",
                "storage",
                "list",
                "--key-prefix",
                "a",
                "--contains",
                "b"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["--page", "pg_empty", "storage", "get", "--area", "local", "missing"]),
            2_000
        ),
        EXIT_ERR
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["--page", "pg_empty", "storage", "set", "--area", "all", "k", "v"]),
            2_000
        ),
        EXIT_USAGE
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&["--page", "pg_empty", "storage", "delete", "--area", "all", "k"]),
            2_000
        ),
        EXIT_USAGE
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&[
                "--page",
                "pg_empty",
                "wait",
                "dom",
                "--selector",
                "#x",
                "--state",
                "absent"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&[
                "--page",
                "pg_empty",
                "wait",
                "dom",
                "--selector",
                "#x",
                "--state",
                "present",
                "--interval",
                "50ms"
            ]),
            150
        ),
        EXIT_TIMEOUT
    );
    assert_eq!(
        execute_devtools_command(
            &c_empty,
            parse_dt(&[
                "--page",
                "pg_empty",
                "wait",
                "dom",
                "--selector",
                "#x",
                "--state",
                "bad"
            ]),
            2_000
        ),
        EXIT_USAGE
    );
    // Invalid global timeout via handle_devtools_command
    assert_eq!(
        super::handle_devtools_command(9900, parse_dt(&["--timeout", "0s", "status"])),
        EXIT_USAGE
    );

    // Server B: 2 online pages -> AMBIGUOUS_PAGE, plus --url/--origin/--tab disambiguation & migrated_from
    let multi_server = rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "pages": [
                    sample_page("pg_one", "tab-one", "https://a.test/one"),
                    sample_page("pg_two", "tab-two", "https://b.test/two")
                ],
                "summaries": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages/pg_one"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "page": sample_page("pg_one", "tab-one", "https://a.test/one"),
                "summary": {
                    "console_count": 0, "console_error_count": 0, "console_warn_count": 0,
                    "network_count": 0, "network_error_count": 0, "has_dom": false,
                    "dom_updated_at_ms": 0, "cookies_count": 0, "local_storage_count": 0,
                    "session_storage_count": 0, "bridge_connected": true
                },
                "migrated_from": "pg_old"
            })))
            .mount(&server)
            .await;
        server
    });
    let c_multi = DevtoolsApiClient::with_base_url(multi_server.uri(), Duration::from_secs(2));
    assert_eq!(
        execute_devtools_command(&c_multi, parse_dt(&["page"]), 2_000),
        EXIT_ERR
    );
    assert_eq!(
        execute_devtools_command(&c_multi, parse_dt(&["--url", "a.test", "page"]), 2_000),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &c_multi,
            parse_dt(&["pages", "--tab", "tab-one", "--state", "discoverable"]),
            2_000
        ),
        EXIT_OK
    );
}

#[test]
fn websocket_watch_text_and_cdp_error_paths() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let addr = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..6 {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.peek(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    if head.starts_with("POST /_bifrost/api/devtools/sessions") {
                        let mut s = stream;
                        let mut req_buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        for _ in 0..8 {
                            let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(50),
                                tokio::io::AsyncReadExt::read(&mut s, &mut chunk),
                            )
                            .await
                            else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req_buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                                let cl = hdrs
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if req_buf.len() >= pos + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let body = r#"{"session_id":"bdt_txt_ws"}"#;
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await;
                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut s).await;
                    } else if head.starts_with("GET /_bifrost/api/devtools/network/traffic/") {
                        let mut s = stream;
                        let mut req_buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        for _ in 0..8 {
                            let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(50),
                                tokio::io::AsyncReadExt::read(&mut s, &mut chunk),
                            )
                            .await
                            else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req_buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                                let cl = hdrs
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if req_buf.len() >= pos + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let body = r#"{"ok":true,"traffic_id":"tr-live-1"}"#;
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await;
                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut s).await;
                    } else if head.starts_with("DELETE /_bifrost/api/devtools/sessions/") {
                        let mut s = stream;
                        let mut req_buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        for _ in 0..8 {
                            let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(50),
                                tokio::io::AsyncReadExt::read(&mut s, &mut chunk),
                            )
                            .await
                            else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req_buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                                let cl = hdrs
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if req_buf.len() >= pos + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let body = r#"{"ok":true,"closed":true}"#;
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await;
                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut s).await;
                    } else if head.contains("/ws") {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                            for msg in [
                                json!({"type": "console", "message": {"level": "info", "text": "hello"}}),
                                json!({"type": "network", "event": {"method": "GET", "status": 200, "url": "https://a.test/x", "resource_type": "fetch", "client_req_id": "cid-1"}}),
                                json!({"type": "node_selected", "node_id": 9}),
                                json!({"type": "disconnected", "reason": "page closed"}),
                            ] {
                                let _ = ws.send(Message::Text(msg.to_string().into())).await;
                            }
                        }
                    } else if head.contains("/cdp/") {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                            if let Some(Ok(Message::Text(req_txt))) = ws.next().await {
                                let req: Value = serde_json::from_str(&req_txt).unwrap_or(Value::Null);
                                let resp = json!({"id": req["id"], "error": {"code": -32601, "message": "method not found"}});
                                let _ = ws.send(Message::Text(resp.to_string().into())).await;
                            }
                        }
                    }
                });
            }
        });
        addr
    });

    let client = DevtoolsApiClient::with_base_url(format!("http://{addr}"), Duration::from_secs(3));
    let filter = WatchFilter {
        allowed_types: HashSet::new(),
        console_levels: Vec::new(),
        console_contains: None,
        network_url: None,
        network_method: None,
        network_status: None,
        resolve_traffic: true,
        duration: Duration::from_secs(2),
        max_events: 10,
    };
    let count = run_watch_session(&client, "pg_1", &filter, DevtoolsFormat::Text).unwrap();
    assert_eq!(count, 4);

    let err = run_cdp_call(
        &client,
        "pg_1",
        "Bad.method",
        json!({}),
        Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(err.payload.code, "CDP_ERROR");
}

#[test]
fn dispatch_watch_tails_cdp_call_and_remaining_cli_branches() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let addr = rt.block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for _ in 0..16 {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let n = stream.peek(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    if head.starts_with("POST /_bifrost/api/devtools/sessions") {
                        let mut s = stream;
                        let mut req_buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        for _ in 0..8 {
                            let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(50),
                                tokio::io::AsyncReadExt::read(&mut s, &mut chunk),
                            )
                            .await
                            else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req_buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                                let cl = hdrs
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if req_buf.len() >= pos + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let body = r#"{"session_id":"bdt_disp_ws"}"#;
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await;
                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut s).await;
                    } else if head.starts_with("DELETE /_bifrost/api/devtools/sessions/") {
                        let mut s = stream;
                        let mut req_buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        for _ in 0..8 {
                            let Ok(Ok(n)) = tokio::time::timeout(
                                Duration::from_millis(50),
                                tokio::io::AsyncReadExt::read(&mut s, &mut chunk),
                            )
                            .await
                            else {
                                break;
                            };
                            if n == 0 {
                                break;
                            }
                            req_buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let hdrs = String::from_utf8_lossy(&req_buf[..pos]);
                                let cl = hdrs
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                if req_buf.len() >= pos + 4 + cl {
                                    break;
                                }
                            }
                        }
                        let body = r#"{"ok":true,"closed":true}"#;
                        let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                        let _ = tokio::io::AsyncWriteExt::write_all(&mut s, resp.as_bytes()).await;
                        let _ = tokio::io::AsyncWriteExt::shutdown(&mut s).await;
                    } else if head.contains("/ws") {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                            let _ = ws
                                .send(Message::Text(
                                    json!({"type": "console", "message": {"level": "error", "text": "tail-err", "at_ms": 1}})
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            let _ = ws
                                .send(Message::Text(
                                    json!({"type": "network", "event": {"method": "GET", "status": 500, "url": "https://a.test/api/err", "resource_type": "fetch"}})
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            let _ = ws.close(None).await;
                        }
                    } else if head.contains("/cdp/") {
                        if let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await {
                            if let Some(Ok(Message::Text(req_txt))) = ws.next().await {
                                let req: Value = serde_json::from_str(&req_txt).unwrap_or(Value::Null);
                                let resp = json!({"id": req["id"], "result": {"ok": true}});
                                let _ = ws.send(Message::Text(resp.to_string().into())).await;
                            }
                        }
                    }
                });
            }
        });
        addr
    });

    let ws_client =
        DevtoolsApiClient::with_base_url(format!("http://{addr}"), Duration::from_secs(3));
    assert_eq!(
        execute_devtools_command(
            &ws_client,
            parse_dt(&[
                "--page",
                "pg_1",
                "watch",
                "--events",
                "console,network",
                "--duration",
                "2s",
                "--max-events",
                "2",
                "--format",
                "json"
            ]),
            3_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &ws_client,
            parse_dt(&[
                "--page",
                "pg_1",
                "console",
                "tail",
                "--level",
                "error",
                "--duration",
                "2s",
                "--max-events",
                "1"
            ]),
            3_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &ws_client,
            parse_dt(&[
                "--page",
                "pg_1",
                "network",
                "tail",
                "--status",
                "5xx",
                "--duration",
                "2s",
                "--max-events",
                "1",
                "--format",
                "json"
            ]),
            3_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &ws_client,
            parse_dt(&["--page", "pg_1", "cdp", "call", "Browser.getVersion"]),
            3_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &ws_client,
            parse_dt(&[
                "--page",
                "pg_1",
                "cdp",
                "call",
                "Browser.getVersion",
                "--format",
                "json"
            ]),
            3_000
        ),
        EXIT_OK
    );

    // Remaining edge branches in mod.rs via wiremock
    let server = rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages/pg_demo/snapshot"))
            .respond_with(ResponseTemplate::new(200).set_body_json(sample_snapshot("pg_demo")))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/network/traffic/cid-500"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"ok": true, "traffic_id": "tr-500"})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/_bifrost/api/traffic/tr-500/replay"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"status": 200, "duration_ms": 10})),
            )
            .mount(&server)
            .await;
        server
    });
    let client = DevtoolsApiClient::with_base_url(server.uri(), Duration::from_secs(2));
    let tmp = tempfile::tempdir().unwrap();
    let snap_f = tmp.path().join("s.json");
    let html_f = tmp.path().join("h.html");

    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&[
                "--page",
                "pg_demo",
                "--fresh",
                "snapshot",
                "--output",
                snap_f.to_str().unwrap(),
                "--format",
                "json"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&[
                "--page",
                "pg_demo",
                "dom",
                "html",
                "--output",
                html_f.to_str().unwrap(),
                "--format",
                "json"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&[
                "--page",
                "pg_demo",
                "console",
                "list",
                "--cursor",
                "1",
                "--limit",
                "1",
                "--include-args",
                "--raw"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&[
                "--page",
                "pg_demo",
                "network",
                "replay",
                "cid-500",
                "--target-url",
                "https://demo.test/r",
                "--format",
                "json"
            ]),
            2_000
        ),
        EXIT_OK
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&[
                "--page",
                "pg_demo",
                "network",
                "replay",
                "cid-500",
                "--header",
                "malformed"
            ]),
            2_000
        ),
        EXIT_USAGE
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["--page", "pg_demo", "network", "replay", "3"]),
            2_000
        ),
        EXIT_ERR
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["--page", "pg_demo", "eval", "1+1", "--stdin"]),
            2_000
        ),
        EXIT_USAGE
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&[
                "--page",
                "pg_demo",
                "eval",
                "--file",
                tmp.path()
                    .join("does-not-exist-bifrost-devtools.js")
                    .to_str()
                    .unwrap()
            ]),
            2_000
        ),
        EXIT_ERR
    );
    assert_eq!(
        execute_devtools_command(
            &client,
            parse_dt(&["--page", "pg_demo", "dom", "tree", "--node-id", "999999"]),
            2_000
        ),
        EXIT_ERR
    );
}

#[test]
fn network_get_with_traffic_falls_back_to_cross_origin_candidates() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/pages/pg_xo/snapshot"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "page": {"page_id": "pg_xo", "url": "https://spa.test/", "state": "discoverable"},
                "network": [{
                    "url": "https://api.other.test/orders",
                    "method": "POST",
                    "status": 500,
                    "resource_type": "Fetch",
                    "at_ms": 20000,
                    "local_req_id": "loc_xo_1"
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/_bifrost/api/devtools/network/traffic-candidates"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "match_confidence": "candidate",
                "candidate_count": 1,
                "candidates": [{"traffic_id": "tr_xo_1", "status": 500}]
            })))
            .mount(&server)
            .await;
        server
    });
    let client = DevtoolsApiClient::with_base_url(server.uri(), Duration::from_secs(3));
    let code = execute_devtools_command(
        &client,
        parse_dt(&[
            "--page",
            "pg_xo",
            "network",
            "get",
            "loc_xo_1",
            "--with-traffic",
            "--format",
            "json",
        ]),
        3_000,
    );
    assert_eq!(code, EXIT_OK);
}
