use std::collections::HashSet;
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use crate::cli::DevtoolsFormat;

use super::client_api::{DevtoolsApiClient, DevtoolsCliError, DevtoolsResult};
use super::format::{print_json, status_matches};

fn build_ws_request(
    client: &DevtoolsApiClient,
    api_path: &str,
) -> DevtoolsResult<tokio_tungstenite::tungstenite::http::Request<()>> {
    let ws_url = client.ws_url(api_path);
    let mut req = ws_url.as_str().into_client_request().map_err(|e| {
        DevtoolsCliError::new("WS_ERROR", format!("invalid websocket url {ws_url}: {e}"))
    })?;
    if let Some(token) = client.bearer_token() {
        if let Ok(val) = HeaderValue::from_str(&format!("Bearer {token}")) {
            req.headers_mut().insert("Authorization", val);
        }
    }
    Ok(req)
}

#[derive(Debug, Clone)]
pub struct WatchFilter {
    pub allowed_types: HashSet<String>,
    pub console_levels: Vec<String>,
    pub console_contains: Option<String>,
    pub network_url: Option<String>,
    pub network_method: Option<String>,
    pub network_status: Option<String>,
    pub resolve_traffic: bool,
    pub duration: Duration,
    pub max_events: usize,
}

pub fn event_matches_watch_filter(msg: &Value, filter: &WatchFilter) -> bool {
    let Some(ev_type) = msg.get("type").and_then(|v| v.as_str()) else {
        return false;
    };
    if !filter.allowed_types.is_empty() && !filter.allowed_types.contains(ev_type) {
        return false;
    }
    match ev_type {
        "console" => {
            let m = &msg["message"];
            if !filter.console_levels.is_empty() {
                let lvl = m["level"].as_str().unwrap_or("");
                if !filter
                    .console_levels
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(lvl))
                {
                    return false;
                }
            }
            if let Some(sub) = &filter.console_contains {
                if !m["text"].as_str().unwrap_or("").contains(sub.as_str()) {
                    return false;
                }
            }
            true
        }
        "network" => {
            let ev = &msg["event"];
            if let Some(u) = &filter.network_url {
                if !ev["url"].as_str().unwrap_or("").contains(u.as_str()) {
                    return false;
                }
            }
            if let Some(m) = &filter.network_method {
                if !ev["method"].as_str().unwrap_or("").eq_ignore_ascii_case(m) {
                    return false;
                }
            }
            if let Some(st) = &filter.network_status {
                let code = ev["status"].as_u64().map(|n| n as u16);
                if !status_matches(code, st) {
                    return false;
                }
            }
            true
        }
        _ => true,
    }
}

pub fn run_watch_session(
    client: &DevtoolsApiClient,
    page_id: &str,
    filter: &WatchFilter,
    format: DevtoolsFormat,
) -> DevtoolsResult<usize> {
    let session = client.post_json("/devtools/sessions", &json!({ "page_id": page_id }))?;
    let session_id = session["session_id"]
        .as_str()
        .ok_or_else(|| DevtoolsCliError::new("API_ERROR", "missing session_id in response"))?
        .to_string();

    let ws_req = build_ws_request(client, &format!("/devtools/sessions/{session_id}/ws"))?;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DevtoolsCliError::new("RUNTIME_ERROR", format!("tokio runtime: {e}")))?;

    let result = rt.block_on(async {
        let (ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
            .await
            .map_err(|e| {
                DevtoolsCliError::new("WS_ERROR", format!("failed connecting session WS: {e}"))
                    .retryable(true)
            })?;
        let (_, mut reader) = ws_stream.split();
        let deadline = Instant::now() + filter.duration;
        let mut emitted = 0usize;

        while emitted < filter.max_events {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match tokio::time::timeout(remaining, reader.next()).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    let Ok(mut val) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if !event_matches_watch_filter(&val, filter) {
                        continue;
                    }
                    if filter.resolve_traffic && val["type"].as_str() == Some("network") {
                        if let Some(cid) = val["event"]["client_req_id"].as_str() {
                            let encoded = urlencoding::encode(cid);
                            if let Ok(found) =
                                client.try_get_json(&format!("/devtools/network/traffic/{encoded}"))
                            {
                                if let Some(tid) = found["traffic_id"].as_str() {
                                    if let Some(ev) = val["event"].as_object_mut() {
                                        ev.insert("traffic_id".to_string(), json!(tid));
                                    }
                                }
                            }
                        }
                    }
                    match format {
                        DevtoolsFormat::Text => print_watch_event_text(&val),
                        DevtoolsFormat::JsonPretty => print_json(&val, DevtoolsFormat::JsonPretty),
                        DevtoolsFormat::Json | DevtoolsFormat::Ndjson => {
                            print_json(&val, DevtoolsFormat::Ndjson)
                        }
                    }
                    emitted += 1;
                    if val["type"].as_str() == Some("disconnected") {
                        break;
                    }
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) => break,
                Ok(Some(Ok(_))) => continue,
                Ok(Some(Err(err))) => {
                    return Err(DevtoolsCliError::new(
                        "WS_ERROR",
                        format!("session WS error: {err}"),
                    )
                    .retryable(true));
                }
                Err(_) => break,
            }
        }
        Ok(emitted)
    });

    let _ = client.delete_json(&format!("/devtools/sessions/{session_id}"));
    result
}

fn print_watch_event_text(val: &Value) {
    match val["type"].as_str().unwrap_or("") {
        "console" => {
            let m = &val["message"];
            println!(
                "[console:{}] {}",
                m["level"].as_str().unwrap_or("log"),
                m["text"].as_str().unwrap_or("")
            );
        }
        "network" => {
            let ev = &val["event"];
            let status = ev["status"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_else(|| "-".to_string());
            let tid = ev["traffic_id"]
                .as_str()
                .map(|t| format!(" traffic={t}"))
                .unwrap_or_default();
            println!(
                "[network] {} {} {} ({}){}",
                ev["method"].as_str().unwrap_or("GET"),
                status,
                ev["url"].as_str().unwrap_or(""),
                ev["resource_type"].as_str().unwrap_or("other"),
                tid
            );
        }
        "node_selected" => {
            println!(
                "[node_selected] node_id={}",
                val["node_id"].as_u64().unwrap_or(0)
            );
        }
        "disconnected" => {
            println!(
                "[disconnected] {}",
                val["reason"].as_str().unwrap_or("disconnected")
            );
        }
        other => println!("[{other}] {}", val),
    }
}

pub fn run_cdp_call(
    client: &DevtoolsApiClient,
    page_id: &str,
    method: &str,
    params: Value,
    timeout: Duration,
) -> DevtoolsResult<Value> {
    let encoded = urlencoding::encode(page_id);
    let mut ws_req = build_ws_request(client, &format!("/devtools/cdp/{encoded}"))?;
    if !ws_req.headers().contains_key("Origin") {
        ws_req
            .headers_mut()
            .insert("Origin", HeaderValue::from_static("http://127.0.0.1"));
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| DevtoolsCliError::new("RUNTIME_ERROR", format!("tokio runtime: {e}")))?;

    rt.block_on(async {
        let (ws_stream, _) =
            tokio::time::timeout(timeout, tokio_tungstenite::connect_async(ws_req))
                .await
                .map_err(|_| DevtoolsCliError::timeout("CDP WebSocket connection timed out"))?
                .map_err(|e| {
                    DevtoolsCliError::new("WS_ERROR", format!("failed connecting CDP WS: {e}"))
                })?;
        let (mut writer, mut reader) = ws_stream.split();
        let req_payload = json!({
            "id": 1,
            "method": method,
            "params": params,
        });
        writer
            .send(Message::Text(req_payload.to_string().into()))
            .await
            .map_err(|e| DevtoolsCliError::new("WS_ERROR", format!("CDP send failed: {e}")))?;

        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(DevtoolsCliError::timeout(format!(
                    "CDP method '{method}' timed out"
                )));
            }
            let remaining = deadline.saturating_duration_since(now);
            match tokio::time::timeout(remaining, reader.next()).await {
                Ok(Some(Ok(Message::Text(text)))) => {
                    let Ok(val) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if val.get("id").and_then(|v| v.as_u64()) == Some(1) {
                        let _ = writer.close().await;
                        if let Some(err) = val.get("error") {
                            let msg = err["message"]
                                .as_str()
                                .unwrap_or("CDP method returned an error");
                            return Err(DevtoolsCliError::new("CDP_ERROR", msg));
                        }
                        return Ok(val.get("result").cloned().unwrap_or_else(|| json!({})));
                    }
                }
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) => {
                    return Err(DevtoolsCliError::new(
                        "WS_ERROR",
                        "CDP WebSocket closed before response",
                    ));
                }
                Ok(Some(Ok(_))) => continue,
                Ok(Some(Err(err))) => {
                    return Err(DevtoolsCliError::new(
                        "WS_ERROR",
                        format!("CDP WS error: {err}"),
                    ));
                }
                Err(_) => {
                    return Err(DevtoolsCliError::timeout(format!(
                        "CDP method '{method}' timed out"
                    )));
                }
            }
        }
    })
}
