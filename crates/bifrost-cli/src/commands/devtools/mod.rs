pub mod client_api;
pub mod format;
pub mod rules;
pub mod watch;

use std::collections::HashSet;
use std::io::Read;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::cli::{
    DevtoolsCdpCommands, DevtoolsCommands, DevtoolsConsoleCommands, DevtoolsDomCommands,
    DevtoolsFormat, DevtoolsGlobalArgs, DevtoolsInvocation, DevtoolsNetworkCommands,
    DevtoolsStorageCommands, DevtoolsWaitCommands,
};

use self::client_api::{
    DevtoolsApiClient, DevtoolsCliError, DevtoolsResult, EXIT_OK, EXIT_TIMEOUT,
};
use self::format::{
    find_dom_subtree, is_sensitive_storage_key, mask_storage_value, normalize_storage_area,
    now_unix_ms, parse_duration_ms, parse_since_ms, print_error, print_json, render_dom_tree,
    status_matches, truncate_str, DomTreeRenderOptions,
};
use self::rules::{handle_doctor, handle_rules};
use self::watch::{run_cdp_call, run_watch_session, WatchFilter};

pub fn handle_devtools_command(port: u16, invocation: DevtoolsInvocation) -> i32 {
    let format = invocation.global.format;
    let timeout_ms = match parse_duration_ms(&invocation.global.timeout, 300_000) {
        Ok(ms) => ms,
        Err(err) => {
            print_error(&err, format);
            return err.exit_code;
        }
    };
    let client = DevtoolsApiClient::new(port, Duration::from_millis(timeout_ms));
    execute_devtools_command(&client, invocation, timeout_ms)
}

pub fn execute_devtools_command(
    client: &DevtoolsApiClient,
    invocation: DevtoolsInvocation,
    timeout_ms: u64,
) -> i32 {
    let format = invocation.global.format;
    match run_dispatch(client, invocation, timeout_ms) {
        Ok(code) => code,
        Err(err) => {
            print_error(&err, format);
            err.exit_code
        }
    }
}

fn run_dispatch(
    client: &DevtoolsApiClient,
    invocation: DevtoolsInvocation,
    timeout_ms: u64,
) -> DevtoolsResult<i32> {
    let global = invocation.global;
    let format = global.format;
    match invocation.action {
        DevtoolsCommands::Status => {
            let status = client.get_json("/devtools/status")?;
            let payload = json!({ "ok": true, "status": status });
            match format {
                DevtoolsFormat::Text => {
                    println!("Bifrost DevTools Status");
                    println!(
                        "  Online pages: {} (attached: {}, candidates: {}, stale: {}, denied: {})",
                        status["online_pages"].as_u64().unwrap_or(0),
                        status["attached_pages"].as_u64().unwrap_or(0),
                        status["candidate_pages"].as_u64().unwrap_or(0),
                        status["stale_pages"].as_u64().unwrap_or(0),
                        status["denied_pages"].as_u64().unwrap_or(0),
                    );
                    println!(
                        "  Connected bridges: {}, Active sessions: {}",
                        status["connected_bridges"].as_u64().unwrap_or(0),
                        status["active_sessions"].as_u64().unwrap_or(0),
                    );
                    println!(
                        "  Evaluate audit: {} / {}",
                        status["evaluate_audit_count"].as_u64().unwrap_or(0),
                        status["evaluate_audit_capacity"].as_u64().unwrap_or(0),
                    );
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Doctor { target_url } => {
            handle_doctor(client, target_url.as_deref(), format)?;
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Pages { all, state } => {
            let query = if all {
                "/devtools/pages?all=true&include_summary=true"
            } else {
                "/devtools/pages?online=true&include_summary=true"
            };
            let raw = client.get_json(query)?;
            let summaries_map: std::collections::HashMap<String, Value> = raw["summaries"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            let pid = item["page_id"].as_str()?.to_string();
                            Some((pid, item["summary"].clone()))
                        })
                        .collect()
                })
                .unwrap_or_default();

            let mut pages: Vec<Value> = raw["pages"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|p| {
                    if let Some(u) = &global.url {
                        if !p["url"].as_str().unwrap_or("").contains(u.as_str()) {
                            return false;
                        }
                    }
                    if let Some(o) = &global.origin {
                        if !p["origin"].as_str().unwrap_or("").contains(o.as_str()) {
                            return false;
                        }
                    }
                    if let Some(tab) = &global.tab {
                        if p["tab_id"].as_str() != Some(tab.as_str()) {
                            return false;
                        }
                    }
                    if let Some(st) = &state {
                        if !p["state"].as_str().unwrap_or("").eq_ignore_ascii_case(st) {
                            return false;
                        }
                    }
                    true
                })
                .map(|mut p| {
                    if let Some(pid) = p["page_id"].as_str() {
                        if let Some(summary) = summaries_map.get(pid) {
                            if let Some(obj) = p.as_object_mut() {
                                obj.insert("summary".to_string(), summary.clone());
                            }
                        }
                    }
                    p
                })
                .collect();

            let total = pages.len();
            match format {
                DevtoolsFormat::Text => {
                    if pages.is_empty() {
                        println!("No DevTools pages found.");
                        println!("hint: run `bifrost devtools doctor` to verify devtools:// rules and TLS settings");
                    } else {
                        for p in &pages {
                            let pid = p["page_id"].as_str().unwrap_or("-");
                            let tab = p["tab_id"].as_str().unwrap_or("-");
                            let st = p["state"].as_str().unwrap_or("-");
                            let title = p["title"].as_str().unwrap_or("(untitled)");
                            let url = p["url"].as_str().unwrap_or("-");
                            let cerr = p["summary"]["console_error_count"].as_u64().unwrap_or(0);
                            let nerr = p["summary"]["network_error_count"].as_u64().unwrap_or(0);
                            println!(
                                "{pid}  [{st}]  tab={tab}  err(console={cerr},net={nerr})  {title}  {url}"
                            );
                        }
                    }
                }
                DevtoolsFormat::Ndjson => {
                    for p in pages.drain(..) {
                        print_json(&p, DevtoolsFormat::Ndjson);
                    }
                }
                _ => {
                    print_json(
                        &json!({ "ok": true, "total": total, "pages": pages }),
                        format,
                    );
                }
            }
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Page { page_id } => {
            let mut g = global.clone();
            if page_id.is_some() {
                g.page = page_id;
            }
            let pid = resolve_target_page_id(client, &g)?;
            let encoded = urlencoding::encode(&pid);
            let mut detail = client.get_json(&format!("/devtools/pages/{encoded}"))?;
            if let Some(obj) = detail.as_object_mut() {
                obj.insert("ok".to_string(), json!(true));
            }
            match format {
                DevtoolsFormat::Text => {
                    let p = &detail["page"];
                    let s = &detail["summary"];
                    println!("Page: {}", p["page_id"].as_str().unwrap_or("-"));
                    if let Some(m) = detail["migrated_from"].as_str() {
                        println!("  Migrated from: {m}");
                    }
                    println!("  Tab ID: {}", p["tab_id"].as_str().unwrap_or("-"));
                    println!("  Title: {}", p["title"].as_str().unwrap_or("(untitled)"));
                    println!("  URL: {}", p["url"].as_str().unwrap_or("-"));
                    println!(
                        "  State: {}  Mode: {}  Bridge connected: {}",
                        p["state"].as_str().unwrap_or("-"),
                        p["mode"].as_str().unwrap_or("-"),
                        s["bridge_connected"].as_bool().unwrap_or(false)
                    );
                    println!(
                        "  Console: {} ({} errors, {} warns)  Network: {} ({} failed)",
                        s["console_count"].as_u64().unwrap_or(0),
                        s["console_error_count"].as_u64().unwrap_or(0),
                        s["console_warn_count"].as_u64().unwrap_or(0),
                        s["network_count"].as_u64().unwrap_or(0),
                        s["network_error_count"].as_u64().unwrap_or(0),
                    );
                    println!(
                        "  Storage: cookies={}, local={}, session={}",
                        s["cookies_count"].as_u64().unwrap_or(0),
                        s["local_storage_count"].as_u64().unwrap_or(0),
                        s["session_storage_count"].as_u64().unwrap_or(0),
                    );
                }
                _ => print_json(&detail, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Rules { action } => {
            handle_rules(client, action, format)?;
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Diagnose {
            since,
            console_limit,
            network_limit,
            with_traffic_errors,
        } => {
            let since_ms = parse_since_ms(&since)?;
            let pid = resolve_target_page_id(client, &global)?;
            let snap = fetch_page_snapshot(client, &pid, "full", global.fresh, timeout_ms)?;
            let page = &snap["page"];
            let console_all = snap["console"].as_array().cloned().unwrap_or_default();
            let network_all = snap["network"].as_array().cloned().unwrap_or_default();

            let console_issues: Vec<Value> = console_all
                .iter()
                .filter(|m| {
                    let lvl = m["level"].as_str().unwrap_or("");
                    let at = m["at_ms"].as_u64().unwrap_or(0);
                    (lvl.eq_ignore_ascii_case("error")
                        || lvl.eq_ignore_ascii_case("warn")
                        || lvl.eq_ignore_ascii_case("warning"))
                        && at >= since_ms
                })
                .rev()
                .take(console_limit)
                .cloned()
                .collect();

            let mut failed_network: Vec<Value> = network_all
                .iter()
                .filter(|e| {
                    let st = e["status"].as_u64().map(|n| n as u16);
                    let at = e["at_ms"].as_u64().unwrap_or(0);
                    status_matches(st, "failed") && at >= since_ms
                })
                .rev()
                .take(network_limit)
                .cloned()
                .collect();

            if with_traffic_errors {
                for item in &mut failed_network {
                    if let Some(cid) = item["client_req_id"].as_str() {
                        if let Some(tid) = lookup_traffic_id_with_retry(client, cid, 500) {
                            if let Some(obj) = item.as_object_mut() {
                                obj.insert("traffic_id".to_string(), json!(tid));
                                if let Ok(tr) = client.try_get_json(&format!(
                                    "/traffic/{}",
                                    urlencoding::encode(&tid)
                                )) {
                                    obj.insert(
                                        "traffic_summary".to_string(),
                                        json!({
                                            "status": tr["status"],
                                            "duration_ms": tr["duration_ms"],
                                            "response_size": tr["response_size"],
                                            "matched_rules": tr["matched_rules"],
                                        }),
                                    );
                                }
                            }
                        }
                    }
                }
            }

            let storage = &snap["storage"];
            let storage_summary = json!({
                "cookies_count": storage["cookies"].as_array().map(|a| a.len()).unwrap_or(0),
                "local_storage_count": storage["local_storage"].as_array().map(|a| a.len()).unwrap_or(0),
                "session_storage_count": storage["session_storage"].as_array().map(|a| a.len()).unwrap_or(0),
            });

            let report = json!({
                "ok": true,
                "page": {
                    "page_id": page["page_id"],
                    "tab_id": page["tab_id"],
                    "title": page["title"],
                    "url": page["url"],
                    "state": page["state"],
                    "mode": page["mode"],
                    "capabilities": page["capabilities"],
                    "device_metrics": page["device_metrics"],
                    "dom_version": page["dom_version"],
                    "bridge_transport": page["bridge_transport"],
                },
                "capture_window": snap["capture_window"],
                "since_ms": since_ms,
                "totals": {
                    "console": console_all.len(),
                    "console_issues_returned": console_issues.len(),
                    "network": network_all.len(),
                    "failed_network_returned": failed_network.len(),
                    "has_dom": !snap["dom_tree"].is_null() || !snap["dom_snapshot"].is_null(),
                },
                "storage_summary": storage_summary,
                "console_issues": console_issues,
                "failed_network": failed_network,
            });

            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Diagnose: {} ({})",
                        page["title"].as_str().unwrap_or("(untitled)"),
                        page["url"].as_str().unwrap_or("-")
                    );
                    println!(
                        "  page_id={}  tab_id={}  state={}",
                        page["page_id"].as_str().unwrap_or("-"),
                        page["tab_id"].as_str().unwrap_or("-"),
                        page["state"].as_str().unwrap_or("-"),
                    );
                    println!(
                        "  Console issues: {} (total cached {})",
                        report["totals"]["console_issues_returned"], report["totals"]["console"]
                    );
                    for m in report["console_issues"].as_array().into_iter().flatten() {
                        let (preview, _) = truncate_str(m["text"].as_str().unwrap_or(""), 160);
                        println!(
                            "    [{}] {}",
                            m["level"].as_str().unwrap_or("error"),
                            preview
                        );
                    }
                    println!(
                        "  Failed network requests: {} (total cached {})",
                        report["totals"]["failed_network_returned"], report["totals"]["network"]
                    );
                    for e in report["failed_network"].as_array().into_iter().flatten() {
                        println!(
                            "    {} {} {} (cid={})",
                            e["method"].as_str().unwrap_or("GET"),
                            e["status"]
                                .as_u64()
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "-".to_string()),
                            e["url"].as_str().unwrap_or("-"),
                            e["client_req_id"].as_str().unwrap_or("-"),
                        );
                    }
                    println!(
                        "  Storage keys: cookies={}, local={}, session={}",
                        storage_summary["cookies_count"],
                        storage_summary["local_storage_count"],
                        storage_summary["session_storage_count"],
                    );
                }
                _ => print_json(&report, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Snapshot { scope, output } => {
            let pid = resolve_target_page_id(client, &global)?;
            let snap = fetch_page_snapshot(client, &pid, &scope, global.fresh, timeout_ms)?;
            if let Some(path) = output {
                let serialized = serde_json::to_string_pretty(&snap).map_err(|e| {
                    DevtoolsCliError::new("IO_ERROR", format!("serialize snapshot: {e}"))
                })?;
                std::fs::write(&path, serialized).map_err(|e| {
                    DevtoolsCliError::new(
                        "IO_ERROR",
                        format!("write snapshot to '{}': {e}", path.display()),
                    )
                })?;
                let meta = json!({
                    "ok": true,
                    "page_id": pid,
                    "scope": snap["scope"],
                    "output": path.display().to_string(),
                });
                match format {
                    DevtoolsFormat::Text => {
                        println!("Saved '{}' snapshot to {}", scope, path.display());
                    }
                    _ => print_json(&meta, format),
                }
            } else {
                print_json(
                    &snap,
                    if format == DevtoolsFormat::Text {
                        DevtoolsFormat::JsonPretty
                    } else {
                        format
                    },
                );
            }
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Dom { action } => handle_dom(client, &global, action, timeout_ms),
        DevtoolsCommands::Console { action } => handle_console(client, &global, action, timeout_ms),
        DevtoolsCommands::Network { action } => handle_network(client, &global, action, timeout_ms),
        DevtoolsCommands::Storage { action } => handle_storage(client, &global, action, timeout_ms),
        DevtoolsCommands::Eval {
            expression,
            file,
            stdin,
            json: parse_as_json,
            max_chars,
            caller,
        } => {
            let expr =
                read_text_input(expression, file.as_deref(), stdin, "JavaScript expression")?;
            let pid = resolve_target_page_id(client, &global)?;
            let caller_id = caller.unwrap_or_else(|| format!("cli:{}", std::process::id()));
            let resp = send_page_command(
                client,
                &pid,
                "runtime.evaluate",
                json!({
                    "expression": expr,
                    "timeout_ms": timeout_ms,
                    "max_result_chars": max_chars.clamp(64, 262_144),
                }),
                Some(caller_id),
                timeout_ms,
            )?;
            let result = resp.get("result").cloned().unwrap_or(Value::Null);
            let has_exception = result.get("exception").and_then(|v| v.as_str()).is_some();
            let parsed_value = if parse_as_json && !has_exception {
                if let Some(v) = result.get("value") {
                    Some(v.clone())
                } else if let Some(desc) = result.get("description").and_then(|v| v.as_str()) {
                    serde_json::from_str::<Value>(desc).ok()
                } else {
                    None
                }
            } else {
                None
            };
            let payload = json!({
                "ok": !has_exception,
                "page_id": pid,
                "result": result,
                "parsed": parsed_value,
            });
            match format {
                DevtoolsFormat::Text => {
                    if let Some(exc) = result.get("exception").and_then(|v| v.as_str()) {
                        eprintln!("Uncaught exception: {exc}");
                    } else if let Some(pv) = &parsed_value {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(pv).unwrap_or_else(|_| pv.to_string())
                        );
                    } else if let Some(desc) = result.get("description").and_then(|v| v.as_str()) {
                        println!("{desc}");
                    } else {
                        println!("{}", result);
                    }
                }
                _ => print_json(&payload, format),
            }
            Ok(if has_exception { 1 } else { EXIT_OK })
        }
        DevtoolsCommands::Audit {
            limit,
            since,
            rejected_only,
        } => {
            let mut path = format!("/devtools/audit/evaluate?limit={limit}");
            if let Some(s) = since {
                let since_ms = parse_since_ms(&s)?;
                path.push_str(&format!("&since={since_ms}"));
            }
            let raw = client.get_json(&path)?;
            let mut records: Vec<Value> = raw.as_array().cloned().unwrap_or_default();
            if rejected_only {
                records.retain(|r| r["rejected_by_allowlist"].as_bool().unwrap_or(false));
            }
            let total = records.len();
            match format {
                DevtoolsFormat::Text => {
                    if records.is_empty() {
                        println!("No evaluate audit records found.");
                    } else {
                        for r in &records {
                            let status = if r["rejected_by_allowlist"].as_bool().unwrap_or(false) {
                                "REJECTED"
                            } else {
                                "ALLOWED"
                            };
                            println!(
                                "{}  [{}]  page={}  caller={}  {}",
                                r["ts_unix_ms"].as_u64().unwrap_or(0),
                                status,
                                r["target_page_id"].as_str().unwrap_or("-"),
                                r["caller_client_id"].as_str().unwrap_or("-"),
                                r["expression_preview"].as_str().unwrap_or(""),
                            );
                        }
                    }
                }
                DevtoolsFormat::Ndjson => {
                    for r in records {
                        print_json(&r, DevtoolsFormat::Ndjson);
                    }
                }
                _ => print_json(
                    &json!({ "ok": true, "total": total, "records": records }),
                    format,
                ),
            }
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Wait { action } => handle_wait(client, &global, action, timeout_ms),
        DevtoolsCommands::Watch {
            events,
            level,
            match_url,
            duration,
            max_events,
        } => {
            let dur_ms = parse_duration_ms(&duration, 3_600_000)?;
            let pid = resolve_target_page_id(client, &global)?;
            let allowed_types: HashSet<String> = events
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            let console_levels = parse_csv(level.as_deref());
            let filter = WatchFilter {
                allowed_types,
                console_levels,
                console_contains: None,
                network_url: match_url,
                network_method: None,
                network_status: None,
                resolve_traffic: false,
                duration: Duration::from_millis(dur_ms),
                max_events,
            };
            let watch_fmt = if format == DevtoolsFormat::Text {
                DevtoolsFormat::Text
            } else {
                DevtoolsFormat::Ndjson
            };
            run_watch_session(client, &pid, &filter, watch_fmt)?;
            Ok(EXIT_OK)
        }
        DevtoolsCommands::Cdp { action } => match action {
            DevtoolsCdpCommands::List => {
                let targets = client.get_json("/devtools/cdp/json/list")?;
                let arr = targets.as_array().cloned().unwrap_or_default();
                match format {
                    DevtoolsFormat::Text => {
                        if arr.is_empty() {
                            println!("No CDP targets online.");
                        } else {
                            for t in &arr {
                                println!(
                                    "{}  {}  {}  {}",
                                    t["id"].as_str().unwrap_or("-"),
                                    t["title"].as_str().unwrap_or("(untitled)"),
                                    t["url"].as_str().unwrap_or("-"),
                                    t["webSocketDebuggerUrl"].as_str().unwrap_or("-"),
                                );
                            }
                        }
                    }
                    _ => print_json(
                        &json!({ "ok": true, "total": arr.len(), "targets": arr }),
                        format,
                    ),
                }
                Ok(EXIT_OK)
            }
            DevtoolsCdpCommands::Call { method, params } => {
                let params_val: Value = serde_json::from_str(&params)
                    .map_err(|e| DevtoolsCliError::usage(format!("invalid --params JSON: {e}")))?;
                let pid = resolve_target_page_id(client, &global)?;
                let res = run_cdp_call(
                    client,
                    &pid,
                    &method,
                    params_val,
                    Duration::from_millis(timeout_ms),
                )?;
                let payload = json!({
                    "ok": true,
                    "page_id": pid,
                    "method": method,
                    "result": res,
                });
                match format {
                    DevtoolsFormat::Text => {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())
                        );
                    }
                    _ => print_json(&payload, format),
                }
                Ok(EXIT_OK)
            }
        },
    }
}

fn handle_dom(
    client: &DevtoolsApiClient,
    global: &DevtoolsGlobalArgs,
    action: DevtoolsDomCommands,
    timeout_ms: u64,
) -> DevtoolsResult<i32> {
    let format = global.format;
    let pid = resolve_target_page_id(client, global)?;
    match action {
        DevtoolsDomCommands::Tree {
            node_id,
            selector,
            max_depth,
            max_nodes,
            max_attr_chars,
            include_text,
        } => {
            let snap = fetch_page_snapshot(client, &pid, "elements", global.fresh, timeout_ms)?;
            let dom_tree = snap
                .get("dom_tree")
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    DevtoolsCliError::new("NO_DOM", "DOM tree is not available yet for this page")
                        .retryable(true)
                        .with_hint(
                            "Re-run with --fresh to request a live DOM snapshot from the page",
                        )
                })?;
            let subtree = find_dom_subtree(dom_tree, node_id, selector.as_deref()).ok_or_else(|| {
                DevtoolsCliError::new(
                    "NODE_NOT_FOUND",
                    "requested nodeId or selector was not found in DOM snapshot",
                )
                .with_hint("Try `bifrost devtools dom query <selector>` for full CSS selectors or pass --fresh")
            })?;
            let rendered = render_dom_tree(
                subtree,
                &DomTreeRenderOptions {
                    max_depth,
                    max_nodes,
                    max_attr_chars,
                    include_text,
                },
            );
            let age_ms = snap["dom_updated_at_ms"]
                .as_u64()
                .filter(|&ts| ts > 0)
                .map(|ts| now_unix_ms().saturating_sub(ts));
            let payload = json!({
                "ok": true,
                "page_id": pid,
                "emitted_nodes": rendered.emitted_nodes,
                "truncated": rendered.truncated,
                "snapshot_age_ms": age_ms,
                "tree": rendered.json_root,
            });
            match format {
                DevtoolsFormat::Text => {
                    for line in &rendered.lines {
                        println!("{line}");
                    }
                    if rendered.truncated {
                        println!(
                            "... truncated at {} nodes (adjust --max-depth / --max-nodes or pass --node-id)",
                            rendered.emitted_nodes
                        );
                    }
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsDomCommands::Query {
            selector,
            text,
            limit,
            include_rect,
            no_attrs,
            max_chars,
        } => {
            let resp = send_page_command(
                client,
                &pid,
                "dom.query",
                json!({
                    "selector": selector,
                    "text": text,
                    "limit": limit,
                    "include_rect": include_rect,
                    "include_attrs": !no_attrs,
                    "max_chars": max_chars,
                    "timeout_ms": timeout_ms,
                }),
                None,
                timeout_ms,
            )?;
            let result = resp.get("result").cloned().unwrap_or(Value::Null);
            let payload = json!({ "ok": true, "page_id": pid, "result": result });
            match format {
                DevtoolsFormat::Text => {
                    let nodes = result["nodes"].as_array().cloned().unwrap_or_default();
                    println!(
                        "Matched {} element(s) (showing {})",
                        result["total"].as_u64().unwrap_or(nodes.len() as u64),
                        nodes.len()
                    );
                    for n in &nodes {
                        let nid = n["node_id"]
                            .as_u64()
                            .map(|v| format!("[{v}]"))
                            .unwrap_or_else(|| "[-]".to_string());
                        let tag = n["tag"].as_str().unwrap_or("node");
                        let id_str = n["id"]
                            .as_str()
                            .map(|s| format!("#{s}"))
                            .unwrap_or_default();
                        let txt = n["text"].as_str().unwrap_or("");
                        println!("  {nid} <{tag}{id_str}> {txt}");
                    }
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsDomCommands::Get {
            target,
            outer_html,
            max_chars,
        } => {
            let params = target_to_dom_params(
                &target,
                json!({
                    "outer_html": outer_html,
                    "max_chars": max_chars,
                    "timeout_ms": timeout_ms,
                }),
            );
            let resp = send_page_command(client, &pid, "dom.get", params, None, timeout_ms)?;
            let result = resp.get("result").cloned().unwrap_or(Value::Null);
            let payload = json!({ "ok": true, "page_id": pid, "node": result });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&result)
                            .unwrap_or_else(|_| result.to_string())
                    );
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsDomCommands::Html {
            selector,
            max_chars,
            output,
        } => {
            let (html, truncated) = if let Some(sel) = selector {
                let resp = send_page_command(
                    client,
                    &pid,
                    "dom.get",
                    json!({
                        "selector": sel,
                        "outer_html": true,
                        "max_chars": max_chars,
                        "timeout_ms": timeout_ms,
                    }),
                    None,
                    timeout_ms,
                )?;
                let h = resp["result"]["outer_html"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let tr = resp["result"]["outer_html_truncated"]
                    .as_bool()
                    .unwrap_or(false);
                (h, tr)
            } else {
                let snap = fetch_page_snapshot(client, &pid, "elements", global.fresh, timeout_ms)?;
                let raw = snap["dom_snapshot"].as_str().unwrap_or_default();
                let (sliced, tr) = truncate_str(raw, max_chars);
                (sliced, tr)
            };

            if let Some(path) = output {
                std::fs::write(&path, &html).map_err(|e| {
                    DevtoolsCliError::new(
                        "IO_ERROR",
                        format!("failed writing HTML to '{}': {e}", path.display()),
                    )
                })?;
                let payload = json!({
                    "ok": true,
                    "page_id": pid,
                    "output": path.display().to_string(),
                    "chars": html.chars().count(),
                    "truncated": truncated,
                });
                match format {
                    DevtoolsFormat::Text => println!("Saved HTML to {}", path.display()),
                    _ => print_json(&payload, format),
                }
            } else {
                match format {
                    DevtoolsFormat::Text => println!("{html}"),
                    _ => print_json(
                        &json!({
                            "ok": true,
                            "page_id": pid,
                            "truncated": truncated,
                            "html": html,
                        }),
                        format,
                    ),
                }
            }
            Ok(EXIT_OK)
        }
        DevtoolsDomCommands::Styles { target, props, all } => {
            let params = target_to_dom_params(
                &target,
                json!({
                    "props": props,
                    "all_styles": all,
                    "timeout_ms": timeout_ms,
                }),
            );
            let resp = send_page_command(client, &pid, "dom.styles", params, None, timeout_ms)?;
            let result = resp.get("result").cloned().unwrap_or(Value::Null);
            let payload = json!({ "ok": true, "page_id": pid, "result": result });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "<{}> rect={}x{} @ ({},{})",
                        result["tag"].as_str().unwrap_or("element"),
                        result["rect"]["width"].as_i64().unwrap_or(0),
                        result["rect"]["height"].as_i64().unwrap_or(0),
                        result["rect"]["x"].as_i64().unwrap_or(0),
                        result["rect"]["y"].as_i64().unwrap_or(0),
                    );
                    if let Some(map) = result["styles"].as_object() {
                        for (k, v) in map {
                            println!("  {k}: {}", v.as_str().unwrap_or(""));
                        }
                    }
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsDomCommands::Highlight { target } => {
            let node_id = resolve_node_id(client, &pid, &target, timeout_ms)?;
            let resp = send_page_command(
                client,
                &pid,
                "dom.highlight",
                json!({ "node_id": node_id }),
                None,
                timeout_ms,
            )?;
            let payload = json!({
                "ok": true,
                "page_id": pid,
                "result": resp["result"],
            });
            match format {
                DevtoolsFormat::Text => println!("Highlighted node_id={node_id}"),
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsDomCommands::HideHighlight => {
            let resp = send_page_command(
                client,
                &pid,
                "dom.hide_highlight",
                json!({}),
                None,
                timeout_ms,
            )?;
            let payload = json!({ "ok": true, "page_id": pid, "result": resp["result"] });
            match format {
                DevtoolsFormat::Text => println!("Highlight hidden"),
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsDomCommands::Inspect { wait } => {
            let _ = send_page_command(client, &pid, "dom.inspect", json!({}), None, timeout_ms)?;
            if !wait {
                let payload = json!({ "ok": true, "page_id": pid, "inspecting": true });
                match format {
                    DevtoolsFormat::Text => {
                        println!("Element picker enabled on page {pid} (use --wait to receive selection)");
                    }
                    _ => print_json(&payload, format),
                }
                return Ok(EXIT_OK);
            }
            let wait_resp = client.post_json_with_timeout(
                "/devtools/wait",
                &json!({
                    "kind": "node_selected",
                    "page_id": pid,
                    "timeout_ms": timeout_ms,
                }),
                Duration::from_millis(timeout_ms + 5_000),
            )?;
            if !wait_resp["matched"].as_bool().unwrap_or(false) {
                return Err(DevtoolsCliError::timeout(
                    "timed out waiting for element selection in target page",
                ));
            }
            let node_id = wait_resp["event"]["node_id"].as_u64().unwrap_or(0);
            let node_detail = if node_id > 0 {
                send_page_command(
                    client,
                    &pid,
                    "dom.get",
                    json!({ "node_id": node_id, "outer_html": false, "timeout_ms": 2000 }),
                    None,
                    2000,
                )
                .ok()
                .and_then(|v| v.get("result").cloned())
            } else {
                None
            };
            let payload = json!({
                "ok": true,
                "page_id": pid,
                "node_id": node_id,
                "waited_ms": wait_resp["waited_ms"],
                "node": node_detail,
            });
            match format {
                DevtoolsFormat::Text => {
                    println!("Selected node_id={node_id}");
                    if let Some(n) = &node_detail {
                        println!(
                            "  <{}> {}",
                            n["tag"].as_str().unwrap_or("node"),
                            n["text"].as_str().unwrap_or("")
                        );
                    }
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
    }
}

fn handle_console(
    client: &DevtoolsApiClient,
    global: &DevtoolsGlobalArgs,
    action: DevtoolsConsoleCommands,
    timeout_ms: u64,
) -> DevtoolsResult<i32> {
    let format = global.format;
    let pid = resolve_target_page_id(client, global)?;
    match action {
        DevtoolsConsoleCommands::List {
            level,
            since,
            contains,
            limit,
            cursor,
            include_args,
            raw,
        } => render_console_list(
            client,
            &pid,
            global.fresh,
            timeout_ms,
            level.as_deref(),
            since.as_deref(),
            contains.as_deref(),
            limit,
            cursor.unwrap_or(0),
            include_args,
            raw,
            format,
        ),
        DevtoolsConsoleCommands::Errors {
            since,
            limit,
            include_args,
        } => render_console_list(
            client,
            &pid,
            global.fresh,
            timeout_ms,
            Some("error,warn,warning"),
            since.as_deref(),
            None,
            limit,
            0,
            include_args,
            false,
            format,
        ),
        DevtoolsConsoleCommands::Tail {
            level,
            contains,
            duration,
            max_events,
        } => {
            let dur_ms = parse_duration_ms(&duration, 3_600_000)?;
            let mut allowed = HashSet::new();
            allowed.insert("console".to_string());
            let filter = WatchFilter {
                allowed_types: allowed,
                console_levels: parse_csv(level.as_deref()),
                console_contains: contains,
                network_url: None,
                network_method: None,
                network_status: None,
                resolve_traffic: false,
                duration: Duration::from_millis(dur_ms),
                max_events,
            };
            let watch_fmt = if format == DevtoolsFormat::Text {
                DevtoolsFormat::Text
            } else {
                DevtoolsFormat::Ndjson
            };
            run_watch_session(client, &pid, &filter, watch_fmt)?;
            Ok(EXIT_OK)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_console_list(
    client: &DevtoolsApiClient,
    pid: &str,
    fresh: bool,
    timeout_ms: u64,
    level: Option<&str>,
    since: Option<&str>,
    contains: Option<&str>,
    limit: usize,
    offset: usize,
    include_args: bool,
    include_raw: bool,
    format: DevtoolsFormat,
) -> DevtoolsResult<i32> {
    let since_ms = match since {
        Some(s) => Some(parse_since_ms(s)?),
        None => None,
    };
    let levels = parse_csv(level);
    let snap = fetch_page_snapshot(client, pid, "console", fresh, timeout_ms)?;
    let all = snap["console"].as_array().cloned().unwrap_or_default();

    let filtered: Vec<Value> = all
        .into_iter()
        .filter(|m| {
            if !levels.is_empty() {
                let lvl = m["level"].as_str().unwrap_or("");
                if !levels.iter().any(|l| l.eq_ignore_ascii_case(lvl)) {
                    return false;
                }
            }
            if let Some(min_ts) = since_ms {
                if m["at_ms"].as_u64().unwrap_or(0) < min_ts {
                    return false;
                }
            }
            if let Some(sub) = contains {
                if !m["text"].as_str().unwrap_or("").contains(sub) {
                    return false;
                }
            }
            true
        })
        .collect();

    let total = filtered.len();
    let page_items: Vec<Value> = filtered
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|mut m| {
            if let Some(obj) = m.as_object_mut() {
                if !include_args {
                    obj.remove("args");
                }
                if !include_raw {
                    obj.remove("raw");
                }
            }
            m
        })
        .collect();
    let returned = page_items.len();
    let next_cursor = (offset + returned < total).then_some(offset + returned);

    match format {
        DevtoolsFormat::Text => {
            if page_items.is_empty() {
                println!("No matching Console messages.");
            } else {
                for m in &page_items {
                    println!(
                        "{}  [{:5}]  {}",
                        m["at_ms"].as_u64().unwrap_or(0),
                        m["level"].as_str().unwrap_or("log"),
                        m["text"].as_str().unwrap_or(""),
                    );
                }
                if let Some(nc) = next_cursor {
                    println!("... showing {returned} of {total} (next --cursor {nc})");
                }
            }
        }
        DevtoolsFormat::Ndjson => {
            for m in page_items {
                print_json(&m, DevtoolsFormat::Ndjson);
            }
        }
        _ => print_json(
            &json!({
                "ok": true,
                "page_id": pid,
                "total": total,
                "returned": returned,
                "truncated": next_cursor.is_some(),
                "next_cursor": next_cursor,
                "messages": page_items,
            }),
            format,
        ),
    }
    Ok(EXIT_OK)
}

fn handle_network(
    client: &DevtoolsApiClient,
    global: &DevtoolsGlobalArgs,
    action: DevtoolsNetworkCommands,
    timeout_ms: u64,
) -> DevtoolsResult<i32> {
    let format = global.format;
    let pid = resolve_target_page_id(client, global)?;
    match action {
        DevtoolsNetworkCommands::List {
            method,
            status,
            resource_type,
            match_url,
            cached,
            only_mapped,
            limit,
        } => {
            let snap = fetch_page_snapshot(client, &pid, "network", global.fresh, timeout_ms)?;
            let all = snap["network"].as_array().cloned().unwrap_or_default();
            let types = parse_csv(resource_type.as_deref());
            let mut filtered: Vec<Value> = all
                .into_iter()
                .enumerate()
                .filter(|(_, ev)| {
                    if let Some(m) = &method {
                        if !ev["method"].as_str().unwrap_or("").eq_ignore_ascii_case(m) {
                            return false;
                        }
                    }
                    if let Some(st) = &status {
                        let code = ev["status"].as_u64().map(|n| n as u16);
                        if !status_matches(code, st) {
                            return false;
                        }
                    }
                    if !types.is_empty() {
                        let rt = ev["resource_type"].as_str().unwrap_or("");
                        if !types.iter().any(|t| t.eq_ignore_ascii_case(rt)) {
                            return false;
                        }
                    }
                    if let Some(u) = &match_url {
                        if !ev["url"].as_str().unwrap_or("").contains(u.as_str()) {
                            return false;
                        }
                    }
                    if let Some(want_cached) = cached {
                        if ev["from_cache"].as_bool() != Some(want_cached) {
                            return false;
                        }
                    }
                    if only_mapped && ev["client_req_id"].as_str().is_none() {
                        return false;
                    }
                    true
                })
                .map(|(idx, mut ev)| {
                    if let Some(obj) = ev.as_object_mut() {
                        obj.insert("index".to_string(), json!(idx + 1));
                    }
                    ev
                })
                .collect();

            let total = filtered.len();
            if filtered.len() > limit {
                filtered = filtered.split_off(filtered.len() - limit);
            }
            let returned = filtered.len();

            match format {
                DevtoolsFormat::Text => {
                    if filtered.is_empty() {
                        println!("No matching Network events.");
                    } else {
                        for ev in &filtered {
                            let idx = ev["index"].as_u64().unwrap_or(0);
                            let st = ev["status"]
                                .as_u64()
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "-".to_string());
                            let cid = ev["client_req_id"].as_str().unwrap_or("-");
                            println!(
                                "#{idx:<4} {:6} {:>3}  {:8}  cid={cid}  {}",
                                ev["method"].as_str().unwrap_or("GET"),
                                st,
                                ev["resource_type"].as_str().unwrap_or("other"),
                                ev["url"].as_str().unwrap_or("-"),
                            );
                        }
                        if total > returned {
                            println!("... showing latest {returned} of {total} events");
                        }
                    }
                }
                DevtoolsFormat::Ndjson => {
                    for ev in filtered {
                        print_json(&ev, DevtoolsFormat::Ndjson);
                    }
                }
                _ => print_json(
                    &json!({
                        "ok": true,
                        "page_id": pid,
                        "total": total,
                        "returned": returned,
                        "truncated": total > returned,
                        "events": filtered,
                    }),
                    format,
                ),
            }
            Ok(EXIT_OK)
        }
        DevtoolsNetworkCommands::Get {
            id,
            with_traffic,
            include_req_body,
            include_res_body,
            max_body_bytes,
            retry_ms,
        } => {
            let snap = fetch_page_snapshot(client, &pid, "network", global.fresh, timeout_ms)?;
            let events = snap["network"].as_array().cloned().unwrap_or_default();
            let ev = find_network_event(&events, &id)?;
            let need_traffic = with_traffic || include_req_body || include_res_body;

            let mut traffic_id = ev["traffic_id"].as_str().map(str::to_string);
            if need_traffic && traffic_id.is_none() {
                if let Some(cid) = ev["client_req_id"].as_str() {
                    traffic_id = lookup_traffic_id_with_retry(client, cid, retry_ms);
                }
            }

            let mut match_confidence = if traffic_id.is_some() {
                "exact"
            } else {
                "none"
            };
            let mut traffic_candidates = Value::Null;
            if need_traffic && traffic_id.is_none() {
                if let Some(url) = ev["url"].as_str().filter(|u| !u.trim().is_empty()) {
                    let method_str = ev["method"].as_str().unwrap_or("GET");
                    let at_ms = ev["at_ms"].as_u64().unwrap_or(0);
                    let qs = format!(
                        "/devtools/network/traffic-candidates?url={}&method={}&at_ms={}&limit=5",
                        urlencoding::encode(url),
                        urlencoding::encode(method_str),
                        at_ms
                    );
                    if let Ok(resp) = client.try_get_json(&qs) {
                        if resp["candidate_count"].as_u64().unwrap_or(0) > 0 {
                            match_confidence = "candidate";
                            traffic_candidates = resp["candidates"].clone();
                        }
                    }
                }
            }

            let mut traffic_detail = Value::Null;
            let mut request_body = Value::Null;
            let mut response_body = Value::Null;
            if let Some(tid) = &traffic_id {
                if need_traffic {
                    let encoded = urlencoding::encode(tid);
                    if let Ok(tr) = client.try_get_json(&format!("/traffic/{encoded}")) {
                        traffic_detail = tr;
                    }
                    if include_req_body {
                        request_body = fetch_traffic_body(
                            client,
                            &format!("/traffic/{encoded}/request-body"),
                            max_body_bytes,
                        );
                    }
                    if include_res_body {
                        response_body = fetch_traffic_body(
                            client,
                            &format!("/traffic/{encoded}/response-body"),
                            max_body_bytes,
                        );
                    }
                }
            }

            let payload = json!({
                "ok": true,
                "page_id": pid,
                "event": ev,
                "traffic_id": traffic_id,
                "match_confidence": match_confidence,
                "traffic": traffic_detail,
                "traffic_candidates": traffic_candidates,
                "request_body": request_body,
                "response_body": response_body,
            });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "{} {} {}",
                        ev["method"].as_str().unwrap_or("GET"),
                        ev["status"]
                            .as_u64()
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "-".to_string()),
                        ev["url"].as_str().unwrap_or("-"),
                    );
                    println!(
                        "  type={}  client_req_id={}  traffic_id={}",
                        ev["resource_type"].as_str().unwrap_or("other"),
                        ev["client_req_id"].as_str().unwrap_or("-"),
                        traffic_id.as_deref().unwrap_or("-"),
                    );
                    if !traffic_detail.is_null() {
                        println!(
                            "  traffic: status={} duration_ms={} req_size={} res_size={}",
                            traffic_detail["status"],
                            traffic_detail["duration_ms"],
                            traffic_detail["request_size"],
                            traffic_detail["response_size"],
                        );
                    }
                    if let Some(body) = request_body.get("data").and_then(|v| v.as_str()) {
                        println!("--- request body ---\n{body}");
                    }
                    if let Some(body) = response_body.get("data").and_then(|v| v.as_str()) {
                        println!("--- response body ---\n{body}");
                    }
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsNetworkCommands::Tail {
            match_url,
            status,
            method,
            with_traffic,
            duration,
            max_events,
        } => {
            let dur_ms = parse_duration_ms(&duration, 3_600_000)?;
            let mut allowed = HashSet::new();
            allowed.insert("network".to_string());
            let filter = WatchFilter {
                allowed_types: allowed,
                console_levels: Vec::new(),
                console_contains: None,
                network_url: match_url,
                network_method: method,
                network_status: status,
                resolve_traffic: with_traffic,
                duration: Duration::from_millis(dur_ms),
                max_events,
            };
            let watch_fmt = if format == DevtoolsFormat::Text {
                DevtoolsFormat::Text
            } else {
                DevtoolsFormat::Ndjson
            };
            run_watch_session(client, &pid, &filter, watch_fmt)?;
            Ok(EXIT_OK)
        }
        DevtoolsNetworkCommands::Replay {
            id,
            headers,
            method,
            target_url,
        } => {
            let snap = fetch_page_snapshot(client, &pid, "network", global.fresh, timeout_ms)?;
            let events = snap["network"].as_array().cloned().unwrap_or_default();
            let ev = find_network_event(&events, &id)?;
            let traffic_id = ev["traffic_id"]
                .as_str()
                .map(str::to_string)
                .or_else(|| {
                    ev["client_req_id"]
                        .as_str()
                        .and_then(|cid| lookup_traffic_id_with_retry(client, cid, 2_000))
                })
                .ok_or_else(|| {
                    DevtoolsCliError::new(
                        "TRAFFIC_NOT_MAPPED",
                        "no Traffic record mapped to this DevTools network event",
                    )
                    .with_hint("Only requests carrying client_req_id and stored in Traffic DB can be replayed")
                })?;

            let mut replay_body = serde_json::Map::new();
            if let Some(m) = method {
                replay_body.insert("method".to_string(), json!(m));
            }
            if let Some(u) = target_url {
                replay_body.insert("url".to_string(), json!(u));
            }
            if !headers.is_empty() {
                let mut pairs = Vec::new();
                for h in headers {
                    let (k, v) = h.split_once(':').ok_or_else(|| {
                        DevtoolsCliError::usage(format!(
                            "invalid --header '{h}', expected Name:Value"
                        ))
                    })?;
                    pairs.push(json!([k.trim(), v.trim()]));
                }
                replay_body.insert("headers".to_string(), Value::Array(pairs));
            }

            let encoded = urlencoding::encode(&traffic_id);
            let res = client.post_json(
                &format!("/traffic/{encoded}/replay"),
                &Value::Object(replay_body),
            )?;
            let payload = json!({
                "ok": true,
                "page_id": pid,
                "traffic_id": traffic_id,
                "replay": res,
            });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Replayed traffic_id={traffic_id} -> status={} duration_ms={}",
                        res["status"], res["duration_ms"]
                    );
                }
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
    }
}

fn handle_storage(
    client: &DevtoolsApiClient,
    global: &DevtoolsGlobalArgs,
    action: DevtoolsStorageCommands,
    timeout_ms: u64,
) -> DevtoolsResult<i32> {
    let format = global.format;
    let pid = resolve_target_page_id(client, global)?;
    match action {
        DevtoolsStorageCommands::List {
            area,
            key_prefix,
            contains,
            show_values,
            redact,
            limit,
        } => {
            let norm_area = normalize_storage_area(&area)?;
            let snap = fetch_page_snapshot(client, &pid, "storage", global.fresh, timeout_ms)?;
            let storage = &snap["storage"];
            let areas: &[&str] = if norm_area == "all" {
                &["cookies", "local_storage", "session_storage"]
            } else {
                &[norm_area]
            };

            let mut out_entries = Vec::new();
            let mut total_matched = 0usize;
            for area_key in areas {
                let pairs = storage[area_key].as_array().cloned().unwrap_or_default();
                let mut count_in_area = 0usize;
                for pair in pairs {
                    let Some(arr) = pair.as_array() else {
                        continue;
                    };
                    let key = arr.first().and_then(|v| v.as_str()).unwrap_or_default();
                    let val = arr.get(1).and_then(|v| v.as_str()).unwrap_or_default();
                    if let Some(pref) = &key_prefix {
                        if !key.starts_with(pref.as_str()) {
                            continue;
                        }
                    }
                    let sensitive = is_sensitive_storage_key(area_key, key);
                    let redacted = redact && !show_values && sensitive;
                    if let Some(sub) = &contains {
                        if !key.contains(sub.as_str()) && !val.contains(sub.as_str()) {
                            continue;
                        }
                    }
                    total_matched += 1;
                    if count_in_area >= limit {
                        continue;
                    }
                    count_in_area += 1;
                    let display_value = if redacted {
                        mask_storage_value(val)
                    } else {
                        val.to_string()
                    };
                    out_entries.push(json!({
                        "area": area_key,
                        "key": key,
                        "value": display_value,
                        "redacted": redacted,
                        "length": val.chars().count(),
                    }));
                }
            }

            let returned = out_entries.len();
            match format {
                DevtoolsFormat::Text => {
                    if out_entries.is_empty() {
                        println!("No matching Storage entries.");
                    } else {
                        for entry in &out_entries {
                            println!(
                                "[{}]  {} = {}",
                                entry["area"].as_str().unwrap_or("-"),
                                entry["key"].as_str().unwrap_or(""),
                                entry["value"].as_str().unwrap_or(""),
                            );
                        }
                        if out_entries
                            .iter()
                            .any(|e| e["redacted"].as_bool().unwrap_or(false))
                        {
                            println!(
                                "hint: pass without --redact (or with --show-values) for plaintext"
                            );
                        }
                    }
                }
                DevtoolsFormat::Ndjson => {
                    for entry in out_entries {
                        print_json(&entry, DevtoolsFormat::Ndjson);
                    }
                }
                _ => print_json(
                    &json!({
                        "ok": true,
                        "page_id": pid,
                        "area": norm_area,
                        "total": total_matched,
                        "returned": returned,
                        "truncated": total_matched > returned,
                        "entries": out_entries,
                    }),
                    format,
                ),
            }
            Ok(EXIT_OK)
        }
        DevtoolsStorageCommands::Get {
            area,
            key,
            show_values,
            redact,
        } => {
            let norm_area = normalize_storage_area(&area)?;
            if norm_area == "all" {
                return Err(DevtoolsCliError::usage(
                    "`storage get` requires a specific --area: cookies, local, or session",
                ));
            }
            let snap = fetch_page_snapshot(client, &pid, "storage", global.fresh, timeout_ms)?;
            let pairs = snap["storage"][norm_area]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let found = pairs.into_iter().find_map(|pair| {
                let arr = pair.as_array()?;
                let k = arr.first()?.as_str()?;
                let v = arr.get(1)?.as_str()?;
                (k == key).then(|| v.to_string())
            });
            let Some(raw_val) = found else {
                return Err(DevtoolsCliError::new(
                    "KEY_NOT_FOUND",
                    format!("key '{key}' not found in {norm_area}"),
                ));
            };
            let redacted = redact && !show_values && is_sensitive_storage_key(norm_area, &key);
            let value = if redacted {
                mask_storage_value(&raw_val)
            } else {
                raw_val.clone()
            };
            let payload = json!({
                "ok": true,
                "page_id": pid,
                "area": norm_area,
                "key": key,
                "value": value,
                "redacted": redacted,
                "length": raw_val.chars().count(),
            });
            match format {
                DevtoolsFormat::Text => println!("{}", payload["value"].as_str().unwrap_or("")),
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsStorageCommands::Set {
            area,
            key,
            value,
            value_file,
            stdin,
        } => {
            let norm_area = normalize_storage_area(&area)?;
            if norm_area == "all" {
                return Err(DevtoolsCliError::usage(
                    "`storage set` requires --area cookies|local|session",
                ));
            }
            let val = read_text_input(value, value_file.as_deref(), stdin, "storage value")?;
            let resp = send_page_command(
                client,
                &pid,
                "storage.set",
                json!({
                    "area": norm_area,
                    "key": key,
                    "value": val,
                    "timeout_ms": timeout_ms,
                }),
                None,
                timeout_ms,
            )?;
            let payload = json!({ "ok": true, "page_id": pid, "result": resp["result"] });
            match format {
                DevtoolsFormat::Text => println!("Updated {norm_area}['{key}']"),
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
        DevtoolsStorageCommands::Delete { area, key } => {
            let norm_area = normalize_storage_area(&area)?;
            if norm_area == "all" {
                return Err(DevtoolsCliError::usage(
                    "`storage delete` requires --area cookies|local|session",
                ));
            }
            let resp = send_page_command(
                client,
                &pid,
                "storage.delete",
                json!({
                    "area": norm_area,
                    "key": key,
                    "timeout_ms": timeout_ms,
                }),
                None,
                timeout_ms,
            )?;
            let payload = json!({ "ok": true, "page_id": pid, "result": resp["result"] });
            match format {
                DevtoolsFormat::Text => println!("Deleted {norm_area}['{key}']"),
                _ => print_json(&payload, format),
            }
            Ok(EXIT_OK)
        }
    }
}

fn handle_wait(
    client: &DevtoolsApiClient,
    global: &DevtoolsGlobalArgs,
    action: DevtoolsWaitCommands,
    timeout_ms: u64,
) -> DevtoolsResult<i32> {
    let format = global.format;
    match action {
        DevtoolsWaitCommands::Page => {
            let req = json!({
                "kind": "page",
                "page_id": global.page,
                "tab_id": global.tab,
                "url": global.url,
                "origin": global.origin,
                "timeout_ms": timeout_ms,
            });
            let resp = client.post_json_with_timeout(
                "/devtools/wait",
                &req,
                Duration::from_millis(timeout_ms + 5_000),
            )?;
            render_wait_response(resp, format)
        }
        DevtoolsWaitCommands::Console {
            level,
            contains,
            regex,
        } => {
            let pid = resolve_optional_page_id(client, global)?;
            let req = json!({
                "kind": "console",
                "page_id": pid,
                "tab_id": global.tab,
                "url": global.url,
                "origin": global.origin,
                "level": level,
                "contains": contains,
                "regex": regex,
                "timeout_ms": timeout_ms,
            });
            let resp = client.post_json_with_timeout(
                "/devtools/wait",
                &req,
                Duration::from_millis(timeout_ms + 5_000),
            )?;
            render_wait_response(resp, format)
        }
        DevtoolsWaitCommands::Network {
            match_url,
            method,
            status,
            with_traffic,
        } => {
            let pid = resolve_optional_page_id(client, global)?;
            let req = json!({
                "kind": "network",
                "page_id": pid,
                "tab_id": global.tab,
                "origin": global.origin,
                "url": match_url,
                "method": method,
                "status": status,
                "timeout_ms": timeout_ms,
            });
            let mut resp = client.post_json_with_timeout(
                "/devtools/wait",
                &req,
                Duration::from_millis(timeout_ms + 5_000),
            )?;
            if with_traffic && resp["matched"].as_bool().unwrap_or(false) {
                if let Some(cid) = resp["event"]["client_req_id"].as_str() {
                    if let Some(tid) = lookup_traffic_id_with_retry(client, cid, 2_000) {
                        if let Some(obj) = resp.as_object_mut() {
                            obj.insert("traffic_id".to_string(), json!(tid));
                        }
                    }
                }
            }
            render_wait_response(resp, format)
        }
        DevtoolsWaitCommands::Dom {
            selector,
            text,
            state,
            interval,
        } => {
            let norm_state = state.trim().to_ascii_lowercase();
            if !matches!(norm_state.as_str(), "present" | "absent" | "visible") {
                return Err(DevtoolsCliError::usage(format!(
                    "invalid --state '{state}', expected present|absent|visible"
                )));
            }
            let interval_ms = parse_duration_ms(&interval, 30_000)?;
            let pid = resolve_target_page_id(client, global)?;
            let started = Instant::now();
            let deadline = started + Duration::from_millis(timeout_ms);

            loop {
                let remaining_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis() as u64;
                if remaining_ms == 0 {
                    return render_wait_response(
                        json!({
                            "matched": false,
                            "kind": "dom",
                            "selector": selector,
                            "state": norm_state,
                            "waited_ms": started.elapsed().as_millis() as u64,
                        }),
                        format,
                    );
                }
                let q_timeout = remaining_ms.clamp(200, 2_000);
                let resp = send_page_command(
                    client,
                    &pid,
                    "dom.query",
                    json!({
                        "selector": selector,
                        "text": text,
                        "limit": 5,
                        "include_rect": norm_state == "visible",
                        "include_attrs": true,
                        "timeout_ms": q_timeout,
                    }),
                    None,
                    q_timeout,
                )?;
                let nodes = resp["result"]["nodes"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let satisfied = match norm_state.as_str() {
                    "present" => !nodes.is_empty(),
                    "absent" => nodes.is_empty(),
                    "visible" => nodes
                        .iter()
                        .any(|n| n["visible"].as_bool().unwrap_or(false)),
                    _ => false,
                };
                if satisfied {
                    return render_wait_response(
                        json!({
                            "matched": true,
                            "kind": "dom",
                            "page_id": pid,
                            "selector": selector,
                            "state": norm_state,
                            "waited_ms": started.elapsed().as_millis() as u64,
                            "nodes": nodes,
                        }),
                        format,
                    );
                }
                let sleep_for = Duration::from_millis(interval_ms)
                    .min(deadline.saturating_duration_since(Instant::now()));
                if sleep_for.is_zero() {
                    continue;
                }
                std::thread::sleep(sleep_for);
            }
        }
    }
}

fn render_wait_response(mut resp: Value, format: DevtoolsFormat) -> DevtoolsResult<i32> {
    let matched = resp["matched"].as_bool().unwrap_or(false);
    if let Some(obj) = resp.as_object_mut() {
        obj.insert("ok".to_string(), json!(matched));
    }
    match format {
        DevtoolsFormat::Text => {
            if matched {
                println!(
                    "Matched {} in {}ms",
                    resp["kind"].as_str().unwrap_or("event"),
                    resp["waited_ms"].as_u64().unwrap_or(0)
                );
                if !resp["event"].is_null() {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&resp["event"])
                            .unwrap_or_else(|_| resp["event"].to_string())
                    );
                }
            } else {
                eprintln!(
                    "Timed out waiting for {} after {}ms",
                    resp["kind"].as_str().unwrap_or("event"),
                    resp["waited_ms"].as_u64().unwrap_or(0)
                );
            }
        }
        _ => print_json(&resp, format),
    }
    Ok(if matched { EXIT_OK } else { EXIT_TIMEOUT })
}

pub fn resolve_target_page_id(
    client: &DevtoolsApiClient,
    global: &DevtoolsGlobalArgs,
) -> DevtoolsResult<String> {
    if let Some(page) = global
        .page
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(page.to_string());
    }
    if let Some(tab) = global
        .tab
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(tab.to_string());
    }
    if global.url.is_none() && global.origin.is_none() {
        if let Ok(env_page) = std::env::var("BIFROST_DEVTOOLS_PAGE") {
            if !env_page.trim().is_empty() {
                return Ok(env_page.trim().to_string());
            }
        }
        if let Ok(env_tab) = std::env::var("BIFROST_DEVTOOLS_TAB") {
            if !env_tab.trim().is_empty() {
                return Ok(env_tab.trim().to_string());
            }
        }
    }

    let raw = client.get_json("/devtools/pages?online=true")?;
    let pages: Vec<Value> = raw["pages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|p| {
            if let Some(u) = &global.url {
                if !p["url"].as_str().unwrap_or("").contains(u.as_str()) {
                    return false;
                }
            }
            if let Some(o) = &global.origin {
                if !p["origin"].as_str().unwrap_or("").contains(o.as_str()) {
                    return false;
                }
            }
            true
        })
        .collect();

    match pages.len() {
        0 => Err(DevtoolsCliError::new(
            "NO_ONLINE_PAGES",
            "no matching online DevTools pages found",
        )
        .retryable(true)
        .with_hint(
            "Run `bifrost devtools doctor` to check devtools:// rules, TLS interception, or reload the target page",
        )),
        1 => Ok(pages[0]["page_id"].as_str().unwrap_or_default().to_string()),
        n => {
            let candidates: Vec<Value> = pages
                .iter()
                .map(|p| {
                    json!({
                        "page_id": p["page_id"],
                        "tab_id": p["tab_id"],
                        "title": p["title"],
                        "url": p["url"],
                    })
                })
                .collect();
            Err(DevtoolsCliError::new(
                "AMBIGUOUS_PAGE",
                format!("found {n} matching online pages; specify --page, --tab, --url, or --origin"),
            )
            .with_candidates(Value::Array(candidates))
            .with_hint("Pass `--page <id>` or `--tab <tab_id>` (or export BIFROST_DEVTOOLS_PAGE)"))
        }
    }
}

fn resolve_optional_page_id(
    client: &DevtoolsApiClient,
    global: &DevtoolsGlobalArgs,
) -> DevtoolsResult<Option<String>> {
    if global.page.is_some() || global.tab.is_some() {
        return resolve_target_page_id(client, global).map(Some);
    }
    Ok(None)
}

fn fetch_page_snapshot(
    client: &DevtoolsApiClient,
    page_id: &str,
    scope: &str,
    fresh: bool,
    timeout_ms: u64,
) -> DevtoolsResult<Value> {
    let encoded = urlencoding::encode(page_id);
    let scope_enc = urlencoding::encode(scope);
    let path = if fresh {
        format!("/devtools/pages/{encoded}/snapshot?scope={scope_enc}&fresh=true&timeout_ms={timeout_ms}")
    } else {
        format!("/devtools/pages/{encoded}/snapshot?scope={scope_enc}")
    };
    client.get_json_with_timeout(&path, Duration::from_millis(timeout_ms + 5_000))
}

fn send_page_command(
    client: &DevtoolsApiClient,
    page_id: &str,
    command: &str,
    params: Value,
    caller_client_id: Option<String>,
    timeout_ms: u64,
) -> DevtoolsResult<Value> {
    let encoded = urlencoding::encode(page_id);
    let mut body = json!({
        "command": command,
        "params": params,
    });
    if let Some(cid) = caller_client_id {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("caller_client_id".to_string(), json!(cid));
        }
    }
    client.post_json_with_timeout(
        &format!("/devtools/pages/{encoded}/commands"),
        &body,
        Duration::from_millis(timeout_ms + 5_000),
    )
}

fn target_to_dom_params(target: &str, mut base: Value) -> Value {
    if let Some(obj) = base.as_object_mut() {
        if let Ok(nid) = target.trim().parse::<u64>() {
            obj.insert("node_id".to_string(), json!(nid));
        } else {
            obj.insert("selector".to_string(), json!(target));
        }
    }
    base
}

fn resolve_node_id(
    client: &DevtoolsApiClient,
    page_id: &str,
    target: &str,
    timeout_ms: u64,
) -> DevtoolsResult<u64> {
    if let Ok(nid) = target.trim().parse::<u64>() {
        return Ok(nid);
    }
    let resp = send_page_command(
        client,
        page_id,
        "dom.get",
        json!({ "selector": target, "timeout_ms": timeout_ms }),
        None,
        timeout_ms,
    )?;
    resp["result"]["node_id"].as_u64().ok_or_else(|| {
        DevtoolsCliError::new(
            "NODE_NOT_FOUND",
            format!("element '{target}' has no assigned nodeId yet; run `devtools dom tree --fresh` first"),
        )
    })
}

fn find_network_event(events: &[Value], id: &str) -> DevtoolsResult<Value> {
    let trimmed = id.trim();
    if let Some(found) = events.iter().find(|ev| {
        ev["client_req_id"].as_str() == Some(trimmed)
            || ev["local_req_id"].as_str() == Some(trimmed)
    }) {
        return Ok(found.clone());
    }
    let idx_str = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if let Ok(one_based) = idx_str.parse::<usize>() {
        if one_based >= 1 && one_based <= events.len() {
            return Ok(events[one_based - 1].clone());
        }
    }
    Err(DevtoolsCliError::new(
        "NETWORK_EVENT_NOT_FOUND",
        format!("network event '{id}' not found; run `bifrost devtools network list` to see available IDs and indices"),
    ))
}

fn lookup_traffic_id_with_retry(
    client: &DevtoolsApiClient,
    client_req_id: &str,
    retry_ms: u64,
) -> Option<String> {
    let encoded = urlencoding::encode(client_req_id);
    let path = format!("/devtools/network/traffic/{encoded}");
    let deadline = Instant::now() + Duration::from_millis(retry_ms);
    loop {
        if let Ok(val) = client.try_get_json(&path) {
            if let Some(tid) = val["traffic_id"].as_str() {
                return Some(tid.to_string());
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

fn fetch_traffic_body(client: &DevtoolsApiClient, api_path: &str, max_bytes: usize) -> Value {
    match client.try_get_json(api_path) {
        Ok(mut val) => {
            if let Some(data) = val.get("data").and_then(|v| v.as_str()) {
                let (sliced, truncated) = truncate_str(data, max_bytes);
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("data".to_string(), json!(sliced));
                    obj.insert("truncated".to_string(), json!(truncated));
                }
            }
            val
        }
        Err((status, msg)) => json!({ "available": false, "status": status, "error": msg }),
    }
}

fn read_text_input(
    inline: Option<String>,
    file: Option<&std::path::Path>,
    from_stdin: bool,
    label: &str,
) -> DevtoolsResult<String> {
    let sources =
        usize::from(inline.is_some()) + usize::from(file.is_some()) + usize::from(from_stdin);
    if sources > 1 {
        return Err(DevtoolsCliError::usage(format!(
            "provide only one source for {label}: inline argument, --file, or --stdin"
        )));
    }
    if let Some(s) = inline {
        return Ok(s);
    }
    if let Some(path) = file {
        return std::fs::read_to_string(path).map_err(|e| {
            DevtoolsCliError::new(
                "IO_ERROR",
                format!("failed reading {label} from '{}': {e}", path.display()),
            )
        });
    }
    if from_stdin {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| DevtoolsCliError::new("IO_ERROR", format!("failed reading stdin: {e}")))?;
        return Ok(buf);
    }
    Err(DevtoolsCliError::usage(format!(
        "missing {label}; provide inline argument, --file, or --stdin"
    )))
}

fn parse_csv(raw: Option<&str>) -> Vec<String> {
    raw.map(|s| {
        s.split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests;
