use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::browser::cdp::{
    decode_png_dimensions, normalize_console_level, quad_center, quad_rect, CdpEventStore,
    CdpSession, MAX_EVENT_BUFFER,
};
use crate::browser::cdp_actions::{
    collect_child_frame_ids, dispatch_tab_command, parse_cdp_ax_nodes, parse_cdp_ax_tree,
    AxCaptureOptions, ResolvedTabIndices,
};
use crate::browser::discovery::{
    build_managed_launch_args, detect_codex_extension_host_in, discover_devtools_active_ports_in,
    parse_devtools_active_port, select_browser_executable, CdpHttpClient, InstalledBrowser,
};
use crate::computer::MouseButton;
use crate::keymap::parse_key_chord;

fn sample_png_base64(width: u32, height: u32) -> String {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    base64::engine::general_purpose::STANDARD.encode(&png)
}

#[test]
fn discovery_edge_cases_and_filesystem_scanners() {
    let dir = tempdir().unwrap();

    // select_browser_executable: explicit existing path, name substring match, fallback to first
    let fake_bin = dir.path().join("custom-browser");
    std::fs::write(&fake_bin, "").unwrap();
    let installed = vec![
        InstalledBrowser {
            family: "chrome".to_string(),
            name: "Google Chrome".to_string(),
            executable_path: "/opt/chrome".to_string(),
        },
        InstalledBrowser {
            family: "brave".to_string(),
            name: "Brave Browser".to_string(),
            executable_path: "/opt/brave".to_string(),
        },
    ];
    assert_eq!(
        select_browser_executable(fake_bin.to_str().unwrap(), &installed).unwrap(),
        fake_bin
    );
    assert_eq!(
        select_browser_executable("Brave", &installed).unwrap(),
        PathBuf::from("/opt/brave")
    );
    assert_eq!(
        select_browser_executable("nonexistent-family", &installed).unwrap(),
        PathBuf::from("/opt/chrome")
    );

    // build_managed_launch_args with proxy=None, headless=false, initial_url=None
    let args = build_managed_launch_args(9444, Path::new("/tmp/p"), None, false, None);
    assert!(!args.iter().any(|a| a.starts_with("--proxy-server")));
    assert!(!args.iter().any(|a| a == "--headless=new"));
    assert_eq!(args.last().map(String::as_str), Some("about:blank"));

    // parse_devtools_active_port edge cases: relative ws_path, missing second line, non-numeric port
    let rel = parse_devtools_active_port(
        "9223\ndevtools/browser/rel-1",
        "Edge",
        Path::new("/tmp/DevToolsActivePort"),
    )
    .unwrap();
    assert_eq!(rel.ws_url, "ws://127.0.0.1:9223/devtools/browser/rel-1");
    let single_line =
        parse_devtools_active_port("9224", "Chrome", Path::new("/tmp/DevToolsActivePort")).unwrap();
    assert_eq!(single_line.ws_url, "ws://127.0.0.1:9224/devtools/browser");
    assert!(parse_devtools_active_port("notaport\n/x", "Chrome", Path::new("/tmp/p")).is_none());

    // discover_devtools_active_ports_in & detect_codex_extension_host_in
    let chrome_dir = dir.path().join("Chrome");
    let edge_dir = dir.path().join("Edge");
    std::fs::create_dir_all(&chrome_dir).unwrap();
    std::fs::create_dir_all(&edge_dir).unwrap();
    std::fs::write(
        chrome_dir.join("DevToolsActivePort"),
        "9333\n/devtools/browser/id-1\n",
    )
    .unwrap();
    std::fs::write(edge_dir.join("DevToolsActivePort"), "invalid").unwrap();
    let dirs = vec![("Chrome", chrome_dir.clone()), ("Edge", edge_dir.clone())];
    let found = discover_devtools_active_ports_in(&dirs);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].port, 9333);

    assert!(!detect_codex_extension_host_in(&dirs));
    let nmh = chrome_dir.join("NativeMessagingHosts");
    std::fs::create_dir_all(&nmh).unwrap();
    std::fs::write(nmh.join("com.openai.codexextension.json"), "{}").unwrap();
    assert!(detect_codex_extension_host_in(&dirs));
}

#[tokio::test]
async fn cdp_http_client_success_invalid_json_and_connection_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mode = Arc::new(AtomicUsize::new(0));
    let srv_mode = mode.clone();

    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let m = srv_mode.load(Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first = req.lines().next().unwrap_or("");
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let resp = if m == 0 {
                    // Valid JSON responses + non-page target filtered out
                    let body = if path.starts_with("/json/version") {
                        r#"{"Browser":"Chrome/130","Protocol-Version":"1.3"}"#
                    } else if path.starts_with("/json/list") {
                        r#"[{"id":"p1","type":"page","title":"P","url":"https://a.test"},{"id":"w1","type":"worker","title":"W","url":""}]"#
                    } else if path.starts_with("/json/new") {
                        r#"{"id":"p2","type":"page","title":"N","url":"about:blank"}"#
                    } else {
                        "Target is closing"
                    };
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if m == 1 {
                    // 200 OK with invalid JSON body
                    let body = "not-json";
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else if path.starts_with("/json/new") && method == "PUT" {
                    "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                } else {
                    "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 3\r\nConnection: close\r\n\r\nerr"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let client = CdpHttpClient::new();
    let ep = format!("http://127.0.0.1:{port}");

    // Mode 0: valid responses
    let ver = client.probe_version(&ep).await.unwrap();
    assert_eq!(ver.browser, "Chrome/130");
    let tabs = client.list_tabs(&ep).await.unwrap();
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].id, "p1");
    let opened = client.open_tab(&ep, "about:blank").await.unwrap();
    assert_eq!(opened.id, "p2");
    let closed = client.close_tab(&ep, "p2").await.unwrap();
    assert_eq!(closed["closed"], "p2");

    // Mode 1: invalid JSON body errors
    mode.store(1, Ordering::SeqCst);
    assert!(client.probe_version(&ep).await.is_err());
    assert!(client.list_tabs(&ep).await.is_err());
    assert!(client.open_tab(&ep, "about:blank").await.is_err());

    // Mode 2: 405 fallback also returning 500
    mode.store(2, Ordering::SeqCst);
    assert!(client.open_tab(&ep, "about:blank").await.is_err());

    // Closed port: network connection errors on all 4 methods
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_ep = format!(
        "http://127.0.0.1:{}",
        dead_listener.local_addr().unwrap().port()
    );
    drop(dead_listener);
    assert!(client.probe_version(&dead_ep).await.is_err());
    assert!(client.list_tabs(&dead_ep).await.is_err());
    assert!(client.open_tab(&dead_ep, "about:blank").await.is_err());
    assert!(client.close_tab(&dead_ep, "p1").await.is_err());
}

#[test]
fn cdp_event_store_png_quad_and_ax_parser_edge_cases() {
    let mut store = CdpEventStore::default();

    // Runtime.consoleAPICalled: missing args, null, description, unserializableValue, type, default
    store.record(
        "Runtime.consoleAPICalled",
        &json!({ "type": "", "timestamp": -5.0 }),
    );
    store.record(
        "Runtime.consoleAPICalled",
        &json!({
            "type": "info",
            "timestamp": 1700000000.5,
            "args": [
                { "value": null },
                { "description": "Object(foo)" },
                { "unserializableValue": "NaN" },
                { "type": "symbol" },
                {}
            ]
        }),
    );
    assert_eq!(store.console_messages[0].level, "log");
    assert_eq!(store.console_messages[0].text, "");
    assert_eq!(
        store.console_messages[1].text,
        "null Object(foo) NaN symbol undefined"
    );
    assert_eq!(normalize_console_level("   "), "log");

    // Runtime.exceptionThrown fallback to stackTrace callFrames + exception.value / text / default
    store.record(
        "Runtime.exceptionThrown",
        &json!({
            "exceptionDetails": {
                "exception": { "value": "val-err" },
                "stackTrace": { "callFrames": [{ "url": "https://s.test/a.js", "lineNumber": 7 }] }
            }
        }),
    );
    assert_eq!(store.console_messages.back().unwrap().text, "val-err");
    assert_eq!(
        store.console_messages.back().unwrap().url.as_deref(),
        Some("https://s.test/a.js")
    );
    assert_eq!(store.console_messages.back().unwrap().line, Some(7));

    store.record("Runtime.exceptionThrown", &json!({}));
    assert_eq!(
        store.console_messages.back().unwrap().text,
        "Uncaught exception"
    );

    // Log.entryAdded without outer "entry"
    store.record(
        "Log.entryAdded",
        &json!({ "level": "warning", "text": "flat log" }),
    );
    assert_eq!(store.console_messages.back().unwrap().level, "warn");

    // Download update existing guid + unknown guid progress + ring buffer cap
    store.record(
        "Page.downloadWillBegin",
        &json!({ "guid": "d1", "url": "https://a.test/1", "suggestedFilename": "1.bin" }),
    );
    store.record(
        "Page.downloadWillBegin",
        &json!({ "guid": "d1", "url": "https://a.test/2", "suggestedFilename": "2.bin" }),
    );
    assert_eq!(store.downloads.len(), 1);
    assert_eq!(store.downloads[0].suggested_filename, "2.bin");
    store.record(
        "Page.downloadProgress",
        &json!({ "guid": "unknown-guid", "state": "canceled" }),
    );
    assert_eq!(store.downloads.len(), 2);
    for i in 0..(MAX_EVENT_BUFFER + 5) {
        store.record(
            "Browser.downloadProgress",
            &json!({ "guid": format!("g-{i}"), "state": "completed" }),
        );
    }
    assert_eq!(store.downloads.len(), MAX_EVENT_BUFFER);

    // Unknown CDP event method is ignored
    store.record("Network.requestWillBeSent", &json!({}));

    // PNG decoder & quad helpers edge cases
    assert_eq!(decode_png_dimensions(&[0u8; 10]), None);
    assert_eq!(decode_png_dimensions(&[0u8; 32]), None);
    assert!(quad_center(&[json!(1.0), json!(2.0)]).is_err());
    assert!(quad_rect(&[json!(1.0), json!(2.0)]).is_err());

    // collect_child_frame_ids with empty tree and duplicate ids
    assert!(collect_child_frame_ids(&json!({})).is_empty());
    let dup_tree = json!({
        "frameTree": {
            "frame": { "id": "root" },
            "childFrames": [
                { "frame": { "id": "dup" } },
                { "frame": { "id": "dup" } }
            ]
        }
    });
    assert_eq!(collect_child_frame_ids(&dup_tree), vec!["dup"]);

    // parse_cdp_ax_nodes: missing nodeId, duplicate nodeId, noise nodes, number/bool values, string booleans, max_nodes
    let nodes = vec![
        json!({ "role": { "value": "button" } }),
        json!({ "nodeId": "noise", "role": { "value": "generic" } }),
        json!({
            "nodeId": "n1",
            "role": { "value": "spinbutton" },
            "name": { "value": 42 },
            "value": { "value": true },
            "description": { "value": null },
            "properties": [
                { "name": "focused", "value": { "value": "true" } },
                { "name": "expanded", "value": { "value": "true" } }
            ]
        }),
        json!({ "nodeId": "n1", "role": { "value": "button" }, "name": { "value": "Dup" } }),
        json!({
            "nodeId": "n2",
            "role": { "value": "checkbox" },
            "name": { "value": "Accept" },
            "properties": [
                { "name": "checked", "value": { "value": "true" } },
                { "name": "expanded", "value": { "value": "false" } }
            ]
        }),
        json!({ "nodeId": "n3", "role": { "value": "button" }, "name": { "value": "Truncated" } }),
    ];
    let parsed = parse_cdp_ax_nodes(&nodes, None, 2, 1);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].name.as_deref(), Some("42"));
    assert_eq!(parsed[0].value.as_deref(), Some("true"));
    assert!(parsed[0].focused);
    assert_eq!(parsed[0].expanded, Some(true));
    assert!(parsed[1].selected);
    assert_eq!(parsed[1].expanded, Some(false));
}

#[tokio::test]
async fn cdp_session_ws_protocol_frames_targets_navigate_and_errors() {
    // Connect to closed port -> error
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_ws = format!(
        "ws://127.0.0.1:{}/devtools/browser/x",
        dead.local_addr().unwrap().port()
    );
    drop(dead);
    assert!(CdpSession::connect(&dead_ws).await.is_err());

    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let ws_url = format!("ws://127.0.0.1:{}/devtools/browser/test", ws_addr.port());
    let ready_polls = Arc::new(AtomicUsize::new(0));
    let ready_polls_srv = ready_polls.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let polls = ready_polls_srv.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(msg)) = ws.next().await {
                    let Message::Text(txt) = msg else { continue };
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap();
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

                    match method {
                        "Browser.getVersion" => {
                            // Exercise Ping + Pong + Binary response frame + unmatched sessionId event
                            let _ = ws.send(Message::Ping(vec![1, 2].into())).await;
                            let _ = ws.send(Message::Pong(vec![3].into())).await;
                            let _ = ws
                                .send(Message::Text(
                                    json!({
                                        "method": "Runtime.consoleAPICalled",
                                        "sessionId": "other-session",
                                        "params": { "type": "log", "args": [{ "value": "ignored" }] }
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "no_method": true }).to_string().into(),
                                ))
                                .await;
                            let bin = json!({ "id": id, "result": { "product": "Chrome/131" } })
                                .to_string()
                                .into_bytes();
                            let _ = ws.send(Message::Binary(bin.into())).await;
                        }
                        "Target.getTargets" => {
                            let res = json!({
                                "id": id,
                                "result": {
                                    "targetInfos": [
                                        { "targetId": "t1", "type": "page", "title": "Tab1", "url": "https://a.test" },
                                        { "type": "page", "title": "NoId", "url": "https://b.test" },
                                        { "targetId": "w1", "type": "worker", "title": "Worker", "url": "" }
                                    ]
                                }
                            });
                            let _ = ws.send(Message::Text(res.to_string().into())).await;
                        }
                        "Target.attachToTarget" => {
                            let tid = params["targetId"].as_str().unwrap_or("");
                            let result = if tid == "missing-sid" {
                                json!({})
                            } else {
                                json!({ "sessionId": "sid-1" })
                            };
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": result }).to_string().into(),
                                ))
                                .await;
                        }
                        "Target.createTarget" => {
                            let url = params["url"].as_str().unwrap_or("");
                            let result = if url.contains("missing-tid") {
                                json!({})
                            } else {
                                json!({ "targetId": "t-created" })
                            };
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": result }).to_string().into(),
                                ))
                                .await;
                        }
                        "Target.closeTarget" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": { "success": true } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        "Log.enable" => {
                            // Non-fatal CDP error during enable_default_domains
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "error": { "code": -32601, "message": "not supported" } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        "Test.invalidJson" => {
                            let _ = ws.send(Message::Text("{bad json".into())).await;
                        }
                        "Test.cdpError" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "error": { "code": -1, "message": "boom" } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        "Test.sendEventsForDrain" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                            let _ = ws.send(Message::Ping(vec![9].into())).await;
                            let _ = ws.send(Message::Pong(vec![8].into())).await;
                            let _ = ws.send(Message::Text("not-json-ignored".into())).await;
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": 99999, "result": {} }).to_string().into(),
                                ))
                                .await;
                            let bin_ev = json!({
                                "method": "Runtime.consoleAPICalled",
                                "sessionId": "sid-1",
                                "params": { "type": "log", "args": [{ "value": "from-binary" }] }
                            })
                            .to_string()
                            .into_bytes();
                            let _ = ws.send(Message::Binary(bin_ev.into())).await;
                        }
                        "Test.closeDuringDrain" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                            let _ = ws.send(Message::Close(None)).await;
                            break;
                        }
                        "Test.dropStream" => {
                            break;
                        }
                        "Page.navigate" => {
                            let url = params["url"].as_str().unwrap_or("");
                            if url.contains("nav-error") {
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "id": id, "result": { "errorText": "net::ERR_FAILED" } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                            } else if url.contains("dom-content") {
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "id": id, "result": { "frameId": "f-dom" } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "method": "Page.domContentEventFired", "params": {} })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                            } else if url.contains("dialog-blocks") {
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "id": id, "result": { "frameId": "f-dlg" } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                                let _ = ws
                                    .send(Message::Text(
                                        json!({
                                            "method": "Page.javascriptDialogOpening",
                                            "params": { "type": "alert", "message": "Stop!" }
                                        })
                                        .to_string()
                                        .into(),
                                    ))
                                    .await;
                            } else {
                                // Returns loaderId without loadEventFired -> forces readyState polling
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "id": id, "result": { "frameId": "f-poll", "loaderId": "l-poll" } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                            }
                        }
                        "Page.captureScreenshot"
                            if params.get("captureBeyondViewport").and_then(Value::as_bool)
                                == Some(true) =>
                        {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": { "data": sample_png_base64(400, 300) } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        "DOM.getBoxModel" => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": { "model": {} } })
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        "Runtime.evaluate" => {
                            let expr = params["expression"].as_str().unwrap_or("");
                            if expr == "document.readyState" {
                                let n = polls.fetch_add(1, Ordering::SeqCst);
                                let st = if n == 0 { "loading" } else { "complete" };
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "id": id, "result": { "result": { "value": st } } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                            } else if expr == "throw 1" {
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "id": id, "result": { "exceptionDetails": { "text": "Uncaught" } } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                            } else {
                                let _ = ws
                                    .send(Message::Text(
                                        json!({ "id": id, "result": { "result": { "value": "ok" } } })
                                            .to_string()
                                            .into(),
                                    ))
                                    .await;
                            }
                        }
                        _ => {
                            let _ = ws
                                .send(Message::Text(
                                    json!({ "id": id, "result": {} }).to_string().into(),
                                ))
                                .await;
                        }
                    }
                }
            });
        }
    });

    let mut session = CdpSession::connect(&ws_url).await.unwrap();
    assert_eq!(session.browser_version().await.unwrap(), "Chrome/131");
    let targets = session.list_page_targets(&ws_url).await.unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].id, "t1");

    assert!(session.attach_to_target("missing-sid").await.is_err());
    session.attach_to_target("t1").await.unwrap();

    assert_eq!(
        session.create_page_target("https://a.test").await.unwrap(),
        "t-created"
    );
    assert!(session
        .create_page_target("https://missing-tid")
        .await
        .is_err());
    session.close_page_target("t-created").await.unwrap();

    // enable_default_domains tolerates non-broken Log.enable error
    session.enable_default_domains().await.unwrap();
    session.record_cdp_event("Page.domContentEventFired", &json!({}));
    assert_eq!(session.load_event_seq(), 1);

    // Invalid JSON and CDP error responses
    assert!(session
        .send_command("Test.invalidJson", json!({}))
        .await
        .is_err());
    assert!(session
        .send_command("Test.cdpError", json!({}))
        .await
        .is_err());

    // drain_events zero timeout + binary/ping/pong/event recording
    assert_eq!(session.drain_events(Duration::ZERO).await.unwrap(), 0);
    session
        .send_command("Test.sendEventsForDrain", json!({}))
        .await
        .unwrap();
    let drained = session
        .drain_events(Duration::from_millis(80))
        .await
        .unwrap();
    assert_eq!(drained, 1);
    assert_eq!(
        session.console_messages().back().unwrap().text,
        "from-binary"
    );

    // Navigate variants: errorText, domcontentloaded, readyState polling fallback, dialog breaking early
    assert!(session
        .navigate("https://nav-error", "load", 0)
        .await
        .is_err());
    let nav_dom = session
        .navigate("https://dom-content", "domcontentloaded", 500)
        .await
        .unwrap();
    assert_eq!(nav_dom["loaded"], true);
    let nav_poll = session
        .navigate("https://poll-ready", "load", 1000)
        .await
        .unwrap();
    assert_eq!(nav_poll["loaded"], true);
    assert_eq!(nav_poll["ready_state"], "complete");
    let nav_dlg = session
        .navigate("https://dialog-blocks", "load", 500)
        .await
        .unwrap();
    assert!(nav_dlg["dialog"].is_object());
    assert!(session.take_pending_dialog().is_some());

    // Screenshot full_page=true vs missing data error
    let shot = session.capture_screenshot(true).await.unwrap();
    assert_eq!(shot.width, Some(400));
    assert!(session.capture_screenshot(false).await.is_err());

    // Missing box model content quad
    assert!(session.resolve_backend_node_center(1).await.is_err());

    // Right/middle mouse click & printable key press (chord.text.is_some())
    session
        .click_point(10.0, 20.0, MouseButton::Right, 1)
        .await
        .unwrap();
    session
        .click_point(10.0, 20.0, MouseButton::Middle, 1)
        .await
        .unwrap();
    let key_a = parse_key_chord("a").unwrap();
    session.press_key(&key_a).await.unwrap();

    // eval_js exceptionDetails error
    assert!(session.eval_js("throw 1").await.is_err());

    // Close during drain sets transport_broken
    session
        .send_command("Test.closeDuringDrain", json!({}))
        .await
        .unwrap();
    assert!(session
        .drain_events(Duration::from_millis(200))
        .await
        .is_err());
    assert!(session.is_broken());

    // Drop stream abruptly before response on a fresh session -> EOF error + broken
    let mut s2 = CdpSession::connect(&ws_url).await.unwrap();
    assert!(s2.send_command("Test.dropStream", json!({})).await.is_err());
    assert!(s2.is_broken());
}

#[tokio::test]
async fn cdp_actions_all_branches_errors_and_dispatch_paths() {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_url = format!(
        "ws://127.0.0.1:{}/devtools/page/act-1",
        ws_listener.local_addr().unwrap().port()
    );
    let idle_polls = Arc::new(AtomicUsize::new(0));
    let idle_polls_srv = idle_polls.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let idle = idle_polls_srv.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap();
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

                    let reply = match method {
                        "Accessibility.getFullAXTree" => {
                            if params.get("frameId").and_then(Value::as_str) == Some("bad-frame") {
                                json!({ "id": id, "error": { "code": -1, "message": "detached frame" } })
                            } else if params.get("frameId").and_then(Value::as_str)
                                == Some("ok-frame")
                            {
                                json!({ "id": id, "result": { "nodes": [
                                    { "nodeId": "c1", "role": { "value": "button" }, "name": { "value": "Child" } }
                                ]}})
                            } else {
                                // 405 interactive buttons + 1 button without backendDOMNodeId -> tests MAX_BOUNDS_ELEMENTS (400) cap
                                let mut nodes = vec![json!({
                                    "nodeId": "noback",
                                    "role": { "value": "button" },
                                    "name": { "value": "NoBackendId" }
                                })];
                                for i in 1..=405 {
                                    nodes.push(json!({
                                        "nodeId": format!("b{i}"),
                                        "backendDOMNodeId": i,
                                        "role": { "value": "button" },
                                        "name": { "value": format!("Btn {i}") }
                                    }));
                                }
                                json!({ "id": id, "result": { "nodes": nodes } })
                            }
                        }
                        "Page.getFrameTree" => json!({
                            "id": id,
                            "result": {
                                "frameTree": {
                                    "frame": { "id": "root" },
                                    "childFrames": [
                                        { "frame": { "id": "bad-frame" } },
                                        { "frame": { "id": "ok-frame" } }
                                    ]
                                }
                            }
                        }),
                        "DOM.getBoxModel" => {
                            let bid = params["backendNodeId"].as_i64().unwrap_or(0);
                            if bid == 1 {
                                json!({ "id": id, "error": { "code": -1, "message": "no box" } })
                            } else if bid == 2 {
                                // Zero-size quad
                                json!({ "id": id, "result": { "model": { "border": [0, 0, 0, 0, 0, 0, 0, 0] } } })
                            } else {
                                json!({ "id": id, "result": { "model": { "content": [0, 0, 20, 0, 20, 10, 0, 10] } } })
                            }
                        }
                        "DOM.resolveNode" => {
                            let bid = params["backendNodeId"].as_i64().unwrap_or(0);
                            if bid == 999 {
                                json!({ "id": id, "result": { "object": {} } })
                            } else {
                                json!({ "id": id, "result": { "object": { "objectId": format!("obj-{bid}") } } })
                            }
                        }
                        "Runtime.evaluate" => {
                            let expr = params["expression"].as_str().unwrap_or("");
                            let by_val = params
                                .get("returnByValue")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            if !by_val {
                                if expr.contains("#exc") {
                                    json!({ "id": id, "result": { "exceptionDetails": { "text": "syntax" } } })
                                } else if expr.contains("#undef") {
                                    json!({ "id": id, "result": { "result": { "type": "undefined" } } })
                                } else if expr.contains("#no-obj") {
                                    json!({ "id": id, "result": { "result": { "type": "object" } } })
                                } else {
                                    json!({ "id": id, "result": { "result": { "type": "object", "objectId": "obj-sel" } } })
                                }
                            } else if expr.contains("getBoundingClientRect")
                                && expr.contains("#bad-rect")
                            {
                                json!({ "id": id, "result": { "result": { "value": {} } } })
                            } else if expr.contains("document.readyState === 'complete'") {
                                let n = idle.fetch_add(1, Ordering::SeqCst);
                                let ready = n >= 1;
                                json!({ "id": id, "result": { "result": { "value": { "ready": ready, "count": 5 } } } })
                            } else if expr.contains("getComputedStyle") {
                                json!({ "id": id, "result": { "result": { "value": true } } })
                            } else {
                                json!({ "id": id, "result": { "result": { "value": "ok" } } })
                            }
                        }
                        "Runtime.callFunctionOn" => {
                            let oid = params["objectId"].as_str().unwrap_or("");
                            if oid == "obj-500" {
                                json!({ "id": id, "result": { "exceptionDetails": { "text": "call failed" } } })
                            } else if params["functionDeclaration"]
                                .as_str()
                                .unwrap_or("")
                                .contains("selected_value")
                            {
                                json!({ "id": id, "result": { "result": { "value": {
                                    "selected_value": "jp",
                                    "selected_label": "Japan",
                                    "selected_index": 2
                                }}}})
                            } else {
                                json!({ "id": id, "result": { "result": { "value": { "kind": "input", "value": "v" } } } })
                            }
                        }
                        "Page.captureScreenshot" => {
                            json!({ "id": id, "result": { "data": sample_png_base64(100, 100) } })
                        }
                        _ => json!({ "id": id, "result": {} }),
                    };
                    let _ = ws.send(Message::Text(reply.to_string().into())).await;
                }
            });
        }
    });

    let mut session = CdpSession::connect(&ws_url).await.unwrap();

    // capture_ax_snapshot (default options) covers bad-frame error, ok-frame, MAX_BOUNDS_ELEMENTS, no-backend-id, box error, zero-size rect
    let snap = session
        .capture_ax_snapshot(Some("T".to_string()), Some("https://a.test".to_string()))
        .await
        .unwrap();
    assert!(snap.elements.len() > 120);

    // max_nodes cap reached before child frame loop finishes + include_bounds = false
    let small_snap = session
        .capture_ax_snapshot_with_options(
            None,
            None,
            &AxCaptureOptions {
                max_depth: 4,
                max_nodes: 10,
                include_bounds: false,
                interactive_only: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(small_snap.elements.len(), 10);

    // Resolver error branches
    assert!(session.resolve_backend_node_object_id(999).await.is_err());
    assert!(session.resolve_selector_object_id("#exc").await.is_err());
    assert!(session.resolve_selector_object_id("#undef").await.is_err());
    assert!(session.resolve_selector_object_id("#no-obj").await.is_err());
    assert!(session.resolve_target_object_id(None, None).await.is_err());
    assert!(session.resolve_selector_center("#bad-rect").await.is_err());

    // set_backend_node_value / set_selector_value / exceptionDetails on callFunctionOn
    session.set_backend_node_value(10, "abc").await.unwrap();
    session.set_selector_value("#inp", "def").await.unwrap();
    assert!(session.set_backend_node_value(500, "err").await.is_err());

    // select_option by label, by index, and exceptionDetails error
    let by_label = session
        .select_option(Some(10), None, None, Some("Japan"), None)
        .await
        .unwrap();
    assert_eq!(by_label["selected_label"], "Japan");
    let by_index = session
        .select_option(None, Some("select"), None, None, Some(2))
        .await
        .unwrap();
    assert_eq!(by_index["selected_index"], 2);
    assert!(session
        .select_option(Some(500), None, Some("jp"), None, None)
        .await
        .is_err());

    // drag_points with non-zero duration_ms (step_delay_ms > 0)
    session
        .drag_points(0.0, 0.0, 20.0, 20.0, 2, 4)
        .await
        .unwrap();

    // upload_files by backend_node_id + missing target error
    session
        .upload_files(Some(10), None, &["/tmp/x.txt".to_string()])
        .await
        .unwrap();
    assert!(session
        .upload_files(None, None, &["/tmp/x.txt".to_string()])
        .await
        .is_err());

    // wait_for with timeout_ms=0 / interval_ms=0 (immediate match) & network_idle ready: false -> true
    let wf_zero = session
        .wait_for(Some(".ok"), None, false, 0, 0)
        .await
        .unwrap();
    assert_eq!(wf_zero["matched"], true);
    let wf_idle = session.wait_for(None, None, true, 2000, 20).await.unwrap();
    assert_eq!(wf_idle["matched"], true);

    // dispatch_tab_command coverage for all remaining branches
    let no_idx = ResolvedTabIndices::default();
    let with_el = ResolvedTabIndices {
        element: Some(crate::browser::cdp_extra::ResolvedElementRef::from_id(10)),
        ..Default::default()
    };

    let shot = dispatch_tab_command(
        &mut session,
        "screenshot",
        "t1",
        &json!({"full_page": true}),
        &no_idx,
    )
    .await
    .unwrap();
    assert_eq!(shot["width"], 100);

    dispatch_tab_command(
        &mut session,
        "click",
        "t1",
        &json!({"x": 10, "y": 20, "button": "right"}),
        &no_idx,
    )
    .await
    .unwrap();
    dispatch_tab_command(
        &mut session,
        "click",
        "t1",
        &json!({"x": 10, "y": 20, "button": "middle"}),
        &no_idx,
    )
    .await
    .unwrap();
    assert!(
        dispatch_tab_command(&mut session, "click", "t1", &json!({}), &no_idx)
            .await
            .is_err()
    );

    dispatch_tab_command(
        &mut session,
        "type_text",
        "t1",
        &json!({"text": "hi"}),
        &with_el,
    )
    .await
    .unwrap();
    assert!(dispatch_tab_command(
        &mut session,
        "select_option",
        "t1",
        &json!({"value": "x"}),
        &no_idx
    )
    .await
    .is_err());
    let up_single = dispatch_tab_command(
        &mut session,
        "upload_file",
        "t1",
        &json!({"file": "/tmp/one.txt"}),
        &with_el,
    )
    .await
    .unwrap();
    assert_eq!(up_single["uploaded_count"], 1);
    assert!(
        dispatch_tab_command(&mut session, "upload_file", "t1", &json!({}), &with_el)
            .await
            .is_err()
    );

    dispatch_tab_command(
        &mut session,
        "press_key",
        "t1",
        &json!({"selector": "#inp", "key": "Enter"}),
        &no_idx,
    )
    .await
    .unwrap();

    for dir in ["up", "down", "left", "right"] {
        dispatch_tab_command(
            &mut session,
            "scroll",
            "t1",
            &json!({"direction": dir, "amount": 50, "x": 10, "y": 10}),
            &no_idx,
        )
        .await
        .unwrap();
    }

    let dlg = dispatch_tab_command(
        &mut session,
        "handle_dialog",
        "t1",
        &json!({"accept": true, "prompt_text": "hello"}),
        &no_idx,
    )
    .await
    .unwrap();
    assert_eq!(dlg["prompt_text"], "hello");

    let con = dispatch_tab_command(&mut session, "console", "t1", &json!({}), &no_idx)
        .await
        .unwrap();
    assert!(con["messages"].is_array());

    // Missing required arguments + unknown command
    assert!(
        dispatch_tab_command(&mut session, "cdp", "t1", &json!({}), &no_idx)
            .await
            .is_err()
    );
    assert!(
        dispatch_tab_command(&mut session, "eval", "t1", &json!({}), &no_idx)
            .await
            .is_err()
    );
    assert!(
        dispatch_tab_command(&mut session, "unknown_cmd", "t1", &json!({}), &no_idx)
            .await
            .is_err()
    );
}

#[test]
fn parses_rich_ax_properties_focused_element_and_frame_ids() {
    let nodes = vec![
        json!({
            "nodeId": "1",
            "role": { "type": "role", "value": "RootWebArea" },
            "name": { "type": "computedString", "value": "Portal" },
            "childIds": ["2", "3", "4", "5"]
        }),
        json!({ "nodeId": "2", "ignored": true, "role": { "value": "generic" } }),
        json!({
            "nodeId": "3",
            "backendDOMNodeId": 42,
            "role": { "value": "textbox" },
            "name": { "value": "Email" },
            "value": { "value": "dev@example.com" },
            "description": { "value": "Work email" },
            "properties": [
                { "name": "focused", "value": { "type": "boolean", "value": true } },
                { "name": "placeholder", "value": { "type": "string", "value": "name@company.com" } },
                { "name": "roledescription", "value": { "type": "string", "value": "email input" } }
            ]
        }),
        json!({
            "nodeId": "4",
            "backendDOMNodeId": 99,
            "role": { "value": "tab" },
            "name": { "value": "Settings" },
            "properties": [
                { "name": "selected", "value": { "type": "boolean", "value": true } },
                { "name": "expanded", "value": { "type": "boolean", "value": false } }
            ]
        }),
        json!({
            "nodeId": "5",
            "backendDOMNodeId": 100,
            "role": { "value": "button" },
            "name": { "value": "Disabled Action" },
            "properties": [
                { "name": "disabled", "value": { "type": "boolean", "value": true } },
                { "name": "expanded", "value": { "type": "boolean", "value": true } }
            ]
        }),
    ];

    let snap = parse_cdp_ax_tree(
        &nodes,
        Some("Portal".to_string()),
        Some("https://example.com".to_string()),
    );
    assert_eq!(snap.elements.len(), 4);
    assert_eq!(snap.focused_element, Some(2));
    assert_eq!(
        snap.elements[1].placeholder.as_deref(),
        Some("name@company.com")
    );
    assert_eq!(snap.elements[1].subrole.as_deref(), Some("email input"));
    assert_eq!(snap.elements[1].description.as_deref(), Some("Work email"));
    assert!(snap.elements[2].selected);
    assert_eq!(snap.elements[2].expanded, Some(false));
    assert!(snap.elements[3].disabled);
    assert_eq!(snap.elements[3].expanded, Some(true));

    let filtered = snap.filter_query("company.com");
    assert_eq!(filtered.elements.len(), 1);
    assert_eq!(filtered.elements[0].index, 2);

    let iframe_nodes = vec![json!({
        "nodeId": "f1",
        "backendDOMNodeId": 301,
        "role": { "value": "button" },
        "name": { "value": "Pay Now" }
    })];
    let sub = parse_cdp_ax_nodes(&iframe_nodes, Some("frame-child-1"), 50, 5);
    assert_eq!(sub.len(), 1);
    assert_eq!(sub[0].index, 5);
    assert_eq!(sub[0].frame_id.as_deref(), Some("frame-child-1"));

    let tree = json!({
        "frameTree": {
            "frame": { "id": "root-frame" },
            "childFrames": [
                {
                    "frame": { "id": "child-1" },
                    "childFrames": [{ "frame": { "id": "grandchild-1" } }]
                },
                { "frame": { "id": "child-2" } }
            ]
        }
    });
    assert_eq!(
        collect_child_frame_ids(&tree),
        vec!["child-1", "grandchild-1", "child-2"]
    );
}

#[test]
fn parse_batch_steps_validates_limits_nesting_and_defaults() {
    use crate::browser::cdp_extra::{parse_batch_steps, ResolvedElementRef, MAX_BATCH_STEPS};

    assert!(parse_batch_steps(&json!({})).is_err());
    assert!(parse_batch_steps(&json!({"steps": []})).is_err());
    assert!(parse_batch_steps(&json!({"steps": [{"args": {}}]})).is_err());
    assert!(parse_batch_steps(&json!({"steps": [{"command": "batch"}]})).is_err());

    let too_many: Vec<Value> = (0..=MAX_BATCH_STEPS)
        .map(|_| json!({"command": "tabs"}))
        .collect();
    assert!(parse_batch_steps(&json!({"steps": too_many})).is_err());

    let (steps, stop) = parse_batch_steps(&json!({
        "steps": [
            {"command": "tabs"},
            {"command": "history", "args": {"limit": 10}}
        ],
        "stop_on_error": false
    }))
    .unwrap();
    assert!(!stop);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].0, "tabs");
    assert_eq!(steps[1].1["limit"], 10);

    let r = ResolvedElementRef::from_id(42);
    assert_eq!(r.oopif_target_id(), None);
    let r_oo = ResolvedElementRef {
        backend_node_id: 99,
        frame_id: Some("oopif:frame-abc".to_string()),
    };
    assert_eq!(r_oo.oopif_target_id(), Some("frame-abc"));
}

#[test]
fn parse_cdp_ax_nodes_interactive_only_filters_before_max_nodes_truncation() {
    use crate::browser::cdp_ax::parse_cdp_ax_nodes_with_options;
    use std::collections::HashSet;

    // Simulate a large table: 1,500 non-interactive row/cell nodes followed by 40 interactive buttons.
    let mut nodes = Vec::with_capacity(1545);
    nodes.push(json!({
        "nodeId": "root",
        "role": { "type": "role", "value": "RootWebArea" },
        "name": { "type": "computedString", "value": "Big Table" },
        "properties": [{ "name": "focused", "value": { "type": "boolean", "value": true } }]
    }));
    for i in 0..1500 {
        nodes.push(json!({
            "nodeId": format!("row-{i}"),
            "parentId": "root",
            "role": { "type": "role", "value": if i % 5 == 0 { "row" } else { "cell" } },
            "name": { "type": "computedString", "value": format!("Cell {i}") }
        }));
    }
    for i in 0..40 {
        nodes.push(json!({
            "nodeId": format!("btn-{i}"),
            "parentId": "root",
            "role": { "type": "role", "value": "button" },
            "name": { "type": "computedString", "value": format!("Action {i}") },
            "backendDOMNodeId": 2000 + i
        }));
    }

    let empty = HashSet::new();
    // With interactive_only=false and max_nodes=1200, buttons after 1500 rows are truncated.
    let (full_els, full_omitted) =
        parse_cdp_ax_nodes_with_options(&nodes, None, 1200, 1, &empty, false);
    assert_eq!(full_els.len(), 1200);
    assert!(full_omitted > 0);
    assert!(!full_els.iter().any(|e| e.role == "button"));

    // With interactive_only=true and max_nodes=30, all non-interactive rows/cells are skipped
    // before counting toward max_nodes, yielding focused root + 29 buttons (and 11 omitted).
    let (inter_els, inter_omitted) =
        parse_cdp_ax_nodes_with_options(&nodes, None, 30, 1, &empty, true);
    assert_eq!(inter_els.len(), 30);
    assert_eq!(inter_omitted, 11);
    assert_eq!(inter_els.iter().filter(|e| e.role == "button").count(), 29);

    // With interactive_only=true and max_nodes=100, all 40 buttons + focused root fit with 0 omitted.
    let (inter_all, inter_all_omitted) =
        parse_cdp_ax_nodes_with_options(&nodes, None, 100, 1, &empty, true);
    assert_eq!(inter_all.len(), 41);
    assert_eq!(inter_all_omitted, 0);
    assert_eq!(inter_all.iter().filter(|e| e.role == "button").count(), 40);
}

#[tokio::test]
async fn scroll_with_feedback_fast_exits_when_scroll_chain_already_at_boundary() {
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let eval_calls = Arc::new(AtomicUsize::new(0));
    let eval_calls_srv = Arc::clone(&eval_calls);

    let srv = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        while let Some(Ok(msg)) = ws.next().await {
            if let tokio_tungstenite::tungstenite::Message::Text(txt) = msg {
                let req: Value = serde_json::from_str(&txt).unwrap();
                let id = req["id"].as_u64().unwrap();
                let method = req["method"].as_str().unwrap_or("");
                let result = match method {
                    "Runtime.evaluate" => {
                        let expr = req["params"]["expression"].as_str().unwrap_or("");
                        if expr.contains("visibilityState") {
                            json!({ "result": { "value": false } })
                        } else {
                            eval_calls_srv.fetch_add(1, Ordering::SeqCst);
                            json!({
                                "result": {
                                    "value": {
                                        "scroll_pos_x": 0.0,
                                        "scroll_pos_y": 0.0,
                                        "chain_x": 0.0,
                                        "chain_y": 0.0,
                                        "max_scroll_x": 0.0,
                                        "max_scroll_y": 0.0,
                                        "at_top": true,
                                        "at_bottom": true,
                                        "can_scroll_up": false,
                                        "can_scroll_down": false,
                                        "can_scroll_left": false,
                                        "can_scroll_right": false
                                    }
                                }
                            })
                        }
                    }
                    _ => json!({}),
                };
                let resp = json!({ "id": id, "result": result });
                ws.send(tokio_tungstenite::tungstenite::Message::Text(
                    resp.to_string().into(),
                ))
                .await
                .unwrap();
            }
        }
    });

    let mut session = CdpSession::connect(&format!("ws://{addr}")).await.unwrap();
    let t0 = std::time::Instant::now();
    let res = session
        .scroll_with_feedback(100.0, 100.0, 0.0, 200.0)
        .await
        .unwrap();
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(res["at_bottom"], true);
    // Only 2 metric reads (before + after); skipped all 4 retry sleeps and DOM fallback.
    assert_eq!(eval_calls.load(Ordering::SeqCst), 2);
    assert!(
        elapsed_ms < 80,
        "boundary fast-exit should not sleep 96ms, got {elapsed_ms}ms"
    );
    drop(session);
    srv.abort();
}
