use super::*;

#[tokio::test]
async fn extension_cdp_session_drains_real_events_for_navigate_console_state_downloads_and_activate(
) {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    write_endpoint_file(dir.path(), port, "tok-stream", BridgeProtocolMode::Bifrost).await;

    let queue = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let activated_tabs = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<i64>::new()));
    let finalized_tabs = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<i64>::new()));
    let q_srv = queue.clone();
    let act_srv = activated_tabs.clone();
    let fin_srv = finalized_tabs.clone();
    let detached = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let detach_srv = detached.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let q = q_srv.clone();
            let act = act_srv.clone();
            let fin = fin_srv.clone();
            let detach = detach_srv.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                let op = req["op"].as_str().unwrap_or("");
                let params = &req["params"];
                let resp = match op {
                    "ping" => json!({"result": {"ok": true}}),
                    "listTabs" => json!({"result": {"tabs": [
                        {"id": 201, "title": "Stream Tab", "url": "https://example.com/stream"},
                        {"id": "malformed", "title": "Invalid id", "url": "https://example.com/bad-id"}
                    ]}}),
                    "activateTab" => {
                        act.lock().push(params["tabId"].as_i64().unwrap_or(0));
                        json!({"result": {"activated": "201", "windowId": 1}})
                    }
                    "createTab" => json!({"result":{"id":202,"url":"about:blank"}}),
                    "detach" => {
                        let id = params["tabId"].as_i64().unwrap();
                        let mut requests = detach.lock();
                        requests.push(id);
                        if requests.len() == 1 {
                            json!({"error":"temporary detach failure"})
                        } else {
                            json!({"result":{"detached":id.to_string()}})
                        }
                    }
                    "finalizeTabs" => {
                        let ids: Vec<i64> = params["tabIds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_i64)
                            .collect();
                        fin.lock().extend(ids.iter().copied());
                        let closed: Vec<String> = ids.iter().map(|n| n.to_string()).collect();
                        json!({"result": {"closed": closed, "count": ids.len()}})
                    }
                    "drainEvents" => {
                        let evs: Vec<Value> = q.lock().drain(..).collect();
                        json!({"result": {"events": evs}})
                    }
                    "executeCdp" => {
                        let method = params["method"].as_str().unwrap_or("");
                        if method == "Page.navigate" {
                            let mut guard = q.lock();
                            guard.push(json!({
                                "method": "Runtime.consoleAPICalled",
                                "params": { "type": "error", "args": [{ "value": "ext console err" }] }
                            }));
                            guard.push(json!({
                                "method": "Browser.downloadWillBegin",
                                "params": { "guid": "ext-dl-1", "url": "https://example.com/a.csv", "suggestedFilename": "a.csv" }
                            }));
                            guard.push(json!({
                                "method": "Browser.downloadProgress",
                                "params": { "guid": "ext-dl-1", "state": "completed" }
                            }));
                            guard.push(json!({ "method": "Page.loadEventFired", "params": {} }));
                            json!({"result": {"frameId": "ext-f", "loaderId": "ext-l"}})
                        } else if method == "Accessibility.getFullAXTree" {
                            json!({"result": {"nodes": [
                                {"nodeId": "1", "role": {"value": "RootWebArea"}, "name": {"value": "Stream"}}
                            ]}})
                        } else {
                            json!({"result": {}})
                        }
                    }
                    _ => json!({"error": "unknown"}),
                };
                let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
            });
        }
    });

    let service = BrowserService::new(AbortSwitch::new());
    let cfg = AutomationConfig::default();

    // navigate receives Page.loadEventFired + console error + download events via drainEvents!
    let nav = service
        .execute_command(
            "navigate",
            &json!({"url": "https://example.com/stream", "wait_until": "load"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(nav["result"]["loaded"], true);
    assert_eq!(nav["result"]["console_error_count"], 1);

    // Queue a pending dialog before calling `state` -> state sees pending_dialog via drainEvents!
    queue.lock().push(json!({
        "method": "Page.javascriptDialogOpening",
        "params": { "type": "alert", "message": "Hello from ext" }
    }));
    let st = service
        .execute_command(
            "state",
            &json!({"include_bounds": false}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st["pending_dialog"]["message"], "Hello from ext");
    assert_eq!(st["console_error_count"], 1);

    // console returns streamed messages & downloads
    let con = service
        .execute_command(
            "console",
            &json!({"level": "error"}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(con["messages"][0]["text"], "ext console err");
    assert_eq!(con["downloads"][0]["guid"], "ext-dl-1");

    // downloads returns completed download over extension transport (including wait_ms branch)
    queue.lock().push(json!({
        "method": "Browser.downloadWillBegin",
        "params": { "guid": "ext-dl-2", "url": "https://example.com/b.csv", "suggestedFilename": "b.csv" }
    }));
    let q_later = queue.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        q_later.lock().push(json!({
            "method": "Browser.downloadProgress",
            "params": { "guid": "ext-dl-2", "state": "completed" }
        }));
    });
    let dl = service
        .execute_command(
            "downloads",
            &json!({"wait_ms": 500}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(dl["downloads"].as_array().unwrap().len(), 2);
    assert_eq!(dl["downloads"][1]["state"], "completed");

    // activate_tab invokes activateTab on extension bridge!
    let act = service
        .execute_command(
            "activate_tab",
            &json!({"tab_id": "201"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(act["activated"], true);
    assert_eq!(*activated_tabs.lock(), vec![201]);

    // wait_for_response drains Network.responseReceived over extension transport!
    let q_net = queue.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        q_net.lock().push(json!({
            "method": "Network.responseReceived",
            "params": {
                "requestId": "ext-req-1",
                "response": { "url": "https://example.com/api/ext", "status": 200, "mimeType": "application/json" }
            }
        }));
    });
    let wr = service
        .execute_command(
            "wait_for_response",
            &json!({"url_pattern": "/api/ext", "status": 200, "timeout_ms": 500}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(wr["matched"], true);
    assert_eq!(wr["response"]["request_id"], "ext-req-1");

    let claim = || async {
        service
            .execute_command(
                "claim_tab",
                &json!({"tab_id":"201"}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap()
    };
    let finalize = || async {
        service
            .execute_command(
                "finalize_tabs",
                &json!({}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
    };

    // Detach failures must not release local ownership or delete the user page.
    claim().await;
    let err = finalize().await.unwrap_err();
    assert!(err.to_string().contains("temporary detach failure"));
    let user_only = finalize().await.unwrap();
    assert_eq!(user_only["released"], json!(["201"]));
    assert_eq!(user_only["closed"], json!([]));
    assert_eq!(*detached.lock(), vec![201, 201]);
    assert!(finalized_tabs.lock().is_empty());

    // With a mixed work set only the temporary tab reaches finalizeTabs.
    service
        .execute_command(
            "open_tab",
            &json!({}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    claim().await;
    let fin = finalize().await.unwrap();
    assert_eq!(fin["count"], 1);
    assert_eq!(fin["released"], json!(["201"]));
    assert_eq!(*detached.lock(), vec![201, 201, 201]);
    assert_eq!(*finalized_tabs.lock(), vec![202]);

    // A malformed bridge response must never become a detach for tab zero.
    service
        .execute_command(
            "claim_tab",
            &json!({"tab_id":"malformed"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert!(finalize()
        .await
        .unwrap_err()
        .to_string()
        .contains("invalid extension tab_id"));
    assert_eq!(*detached.lock(), vec![201, 201, 201]);
    assert_eq!(*finalized_tabs.lock(), vec![202]);
}
