use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{connect_async, tungstenite::Message, MaybeTlsStream, WebSocketStream};

use crate::ax::AxRect;
pub use crate::browser::cdp_actions::parse_cdp_ax_tree;
use crate::browser::extension::ExtensionBridgeClient;
use crate::computer::{MouseButton, ScreenshotOutput};
use crate::config::{AutomationError, Result};
use crate::keymap::KeyChord;

pub const MAX_EVENT_BUFFER: usize = 200;
const DEFAULT_NAVIGATE_TIMEOUT_MS: u64 = 15_000;
const MIN_NAVIGATE_TIMEOUT_MS: u64 = 500;
const MAX_NAVIGATE_TIMEOUT_MS: u64 = 60_000;

pub(crate) fn mouse_button_dom_code(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

pub(crate) const DOM_CLICK_ELEMENT_JS: &str = r#"function(x, y, buttonCode, clickCount) {
  const el = this;
  if (!el) return { found: false, reason: 'target element is null' };
  if (typeof el.scrollIntoView === 'function') {
    el.scrollIntoView({ block: 'center', inline: 'center' });
  }
  if (typeof el.focus === 'function') {
    try { el.focus(); } catch (_) {}
  }
  const count = Math.max(1, Number(clickCount) || 1);
  const btn = Number(buttonCode) || 0;
  const buttons = btn === 0 ? 1 : btn === 2 ? 2 : 4;
  const mkInit = (detail, curButtons) => ({
    bubbles: true,
    cancelable: true,
    composed: true,
    view: window,
    clientX: x,
    clientY: y,
    button: btn,
    buttons: curButtons,
    detail: detail,
  });
  for (let i = 1; i <= count; i++) {
    if (typeof PointerEvent === 'function') {
      el.dispatchEvent(new PointerEvent('pointerdown', Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, mkInit(i, buttons))));
    }
    el.dispatchEvent(new MouseEvent('mousedown', mkInit(i, buttons)));
    if (typeof PointerEvent === 'function') {
      el.dispatchEvent(new PointerEvent('pointerup', Object.assign({ pointerId: 1, pointerType: 'mouse', isPrimary: true }, mkInit(i, 0))));
    }
    el.dispatchEvent(new MouseEvent('mouseup', mkInit(i, 0)));
    if (btn === 0) {
      if (typeof el.click === 'function') {
        el.click();
      } else {
        el.dispatchEvent(new MouseEvent('click', mkInit(i, 0)));
      }
      if (i === 2) {
        el.dispatchEvent(new MouseEvent('dblclick', mkInit(2, 0)));
      }
    } else if (btn === 2) {
      el.dispatchEvent(new MouseEvent('contextmenu', mkInit(i, 0)));
    } else {
      el.dispatchEvent(new MouseEvent('auxclick', mkInit(i, 0)));
    }
  }
  return { found: true, tag: (el.tagName || '').toLowerCase() };
}"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleEvent {
    pub level: String,
    pub text: String,
    pub timestamp_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogEvent {
    pub dialog_type: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadEvent {
    pub guid: String,
    pub url: String,
    pub suggested_filename: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkResponseEvent {
    pub request_id: String,
    pub url: String,
    pub status: u16,
    pub mime_type: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OopifSessionInfo {
    pub session_id: String,
    pub offset_x: f64,
    pub offset_y: f64,
}

#[derive(Debug, Default)]
pub(crate) struct CdpEventStore {
    pub(crate) console_messages: VecDeque<ConsoleEvent>,
    pub(crate) pending_dialog: Option<DialogEvent>,
    pub(crate) downloads: VecDeque<DownloadEvent>,
    pub(crate) network_responses: VecDeque<NetworkResponseEvent>,
    pub(crate) network_finished: VecDeque<String>,
    pub(crate) network_failed: VecDeque<(String, String)>,
    pub(crate) load_event_seq: u64,
    pub(crate) page_load_seq: u64,
}

impl CdpEventStore {
    pub(crate) fn record(&mut self, method: &str, params: &Value) {
        match method {
            "Runtime.consoleAPICalled" => {
                let raw_level = params.get("type").and_then(Value::as_str).unwrap_or("log");
                let level = normalize_console_level(raw_level);
                let text = format_console_args(params.get("args").and_then(Value::as_array));
                let timestamp_ms = parse_cdp_timestamp_ms(params.get("timestamp"));
                let url = params
                    .pointer("/stackTrace/callFrames/0/url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let line = params
                    .pointer("/stackTrace/callFrames/0/lineNumber")
                    .and_then(Value::as_u64);
                self.push_console(ConsoleEvent {
                    level,
                    text,
                    timestamp_ms,
                    url,
                    line,
                });
            }
            "Log.entryAdded" => {
                let entry = params.get("entry").unwrap_or(params);
                let raw_level = entry.get("level").and_then(Value::as_str).unwrap_or("info");
                let level = normalize_console_level(raw_level);
                let text = entry
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let timestamp_ms = parse_cdp_timestamp_ms(entry.get("timestamp"));
                let url = entry
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let line = entry.get("lineNumber").and_then(Value::as_u64);
                self.push_console(ConsoleEvent {
                    level,
                    text,
                    timestamp_ms,
                    url,
                    line,
                });
            }
            "Runtime.exceptionThrown" => {
                let details = params.get("exceptionDetails").unwrap_or(params);
                let text = details
                    .pointer("/exception/description")
                    .and_then(Value::as_str)
                    .or_else(|| details.pointer("/exception/value").and_then(Value::as_str))
                    .or_else(|| details.get("text").and_then(Value::as_str))
                    .unwrap_or("Uncaught exception")
                    .to_string();
                let timestamp_ms = parse_cdp_timestamp_ms(params.get("timestamp"));
                let url = details
                    .get("url")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        details
                            .pointer("/stackTrace/callFrames/0/url")
                            .and_then(Value::as_str)
                    })
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let line = details
                    .get("lineNumber")
                    .and_then(Value::as_u64)
                    .or_else(|| {
                        details
                            .pointer("/stackTrace/callFrames/0/lineNumber")
                            .and_then(Value::as_u64)
                    });
                self.push_console(ConsoleEvent {
                    level: "error".to_string(),
                    text,
                    timestamp_ms,
                    url,
                    line,
                });
            }
            "Page.javascriptDialogOpening" => {
                let dialog_type = params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("alert")
                    .to_string();
                let message = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let default_prompt = params
                    .get("defaultPrompt")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                self.pending_dialog = Some(DialogEvent {
                    dialog_type,
                    message,
                    default_prompt,
                    url,
                });
            }
            "Page.javascriptDialogClosed" => {
                self.pending_dialog = None;
            }
            "Browser.downloadWillBegin" | "Page.downloadWillBegin" => {
                let guid = params
                    .get("guid")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let suggested_filename = params
                    .get("suggestedFilename")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if let Some(existing) = self.downloads.iter_mut().find(|d| d.guid == guid) {
                    existing.url = url;
                    existing.suggested_filename = suggested_filename;
                    existing.state = "inProgress".to_string();
                } else {
                    self.push_download(DownloadEvent {
                        guid,
                        url,
                        suggested_filename,
                        state: "inProgress".to_string(),
                    });
                }
            }
            "Browser.downloadProgress" | "Page.downloadProgress" => {
                let guid = params
                    .get("guid")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let state = params
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("inProgress")
                    .to_string();
                if let Some(existing) = self.downloads.iter_mut().find(|d| d.guid == guid) {
                    existing.state = state;
                } else {
                    self.push_download(DownloadEvent {
                        guid,
                        url: String::new(),
                        suggested_filename: String::new(),
                        state,
                    });
                }
            }
            "Network.responseReceived" => {
                let request_id = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let resp = params.get("response").unwrap_or(params);
                let url = resp
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let status = resp
                    .get("status")
                    .and_then(Value::as_u64)
                    .map(|v| v.min(u16::MAX as u64) as u16)
                    .unwrap_or(0);
                let mime_type = resp
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let timestamp_ms = parse_cdp_timestamp_ms(params.get("timestamp"));
                self.push_network_response(NetworkResponseEvent {
                    request_id,
                    url,
                    status,
                    mime_type,
                    timestamp_ms,
                });
            }
            "Network.loadingFinished" => {
                if let Some(request_id) = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.push_network_finished(request_id.to_string());
                }
            }
            "Network.loadingFailed" => {
                if let Some(request_id) = params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let reason = params
                        .get("errorText")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("loading failed")
                        .to_string();
                    self.push_network_failed(request_id.to_string(), reason);
                }
            }
            "Page.loadEventFired" => {
                self.load_event_seq = self.load_event_seq.saturating_add(1);
                self.page_load_seq = self.page_load_seq.saturating_add(1);
            }
            "Page.domContentEventFired" => {
                self.load_event_seq = self.load_event_seq.saturating_add(1);
            }
            _ => {}
        }
    }

    fn push_console(&mut self, event: ConsoleEvent) {
        if self.console_messages.len() >= MAX_EVENT_BUFFER {
            self.console_messages.pop_front();
        }
        self.console_messages.push_back(event);
    }

    fn push_download(&mut self, event: DownloadEvent) {
        if self.downloads.len() >= MAX_EVENT_BUFFER {
            self.downloads.pop_front();
        }
        self.downloads.push_back(event);
    }

    fn push_network_response(&mut self, event: NetworkResponseEvent) {
        if self.network_responses.len() >= MAX_EVENT_BUFFER {
            self.network_responses.pop_front();
        }
        self.network_responses.push_back(event);
    }

    fn push_network_finished(&mut self, request_id: String) {
        if self.network_finished.iter().any(|id| id == &request_id) {
            return;
        }
        if self.network_finished.len() >= MAX_EVENT_BUFFER * 2 {
            self.network_finished.pop_front();
        }
        self.network_finished.push_back(request_id);
    }

    fn push_network_failed(&mut self, request_id: String, error_text: String) {
        if let Some((_, existing)) = self
            .network_failed
            .iter_mut()
            .find(|(id, _)| id == &request_id)
        {
            *existing = error_text;
            return;
        }
        if self.network_failed.len() >= MAX_EVENT_BUFFER * 2 {
            self.network_failed.pop_front();
        }
        self.network_failed.push_back((request_id, error_text));
    }

    pub(crate) fn is_request_loading_finished(&self, request_id: &str) -> bool {
        self.network_finished.iter().any(|id| id == request_id)
    }

    pub(crate) fn request_loading_failed(&self, request_id: &str) -> Option<&str> {
        self.network_failed
            .iter()
            .rev()
            .find(|(id, _)| id == request_id)
            .map(|(_, reason)| reason.as_str())
    }

    pub(crate) fn console_error_count(&self) -> usize {
        self.console_messages
            .iter()
            .filter(|m| m.level == "error")
            .count()
    }
}

pub fn normalize_console_level(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "warning" | "warn" => "warn".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "log".to_string(),
    }
}

fn format_console_args(args: Option<&Vec<Value>>) -> String {
    let Some(items) = args else {
        return String::new();
    };
    items
        .iter()
        .map(|arg| {
            if let Some(v) = arg.get("value") {
                match v {
                    Value::String(s) => s.clone(),
                    Value::Null => "null".to_string(),
                    other => other.to_string(),
                }
            } else if let Some(desc) = arg.get("description").and_then(Value::as_str) {
                desc.to_string()
            } else if let Some(unser) = arg.get("unserializableValue").and_then(Value::as_str) {
                unser.to_string()
            } else {
                arg.get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("undefined")
                    .to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn parse_cdp_timestamp_ms(val: Option<&Value>) -> u64 {
    let Some(raw) = val.and_then(Value::as_f64) else {
        return now_epoch_ms();
    };
    if !raw.is_finite() || raw <= 0.0 {
        return now_epoch_ms();
    }
    if raw > 1e11 {
        raw as u64
    } else {
        (raw * 1000.0) as u64
    }
}

enum CdpTransport {
    WebSocket(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
    Extension {
        client: ExtensionBridgeClient,
        tab_id: i64,
    },
}

pub struct CdpSession {
    transport: CdpTransport,
    next_id: u64,
    session_id: Option<String>,
    domains_enabled: bool,
    transport_broken: bool,
    pub(crate) events: CdpEventStore,
    pub(crate) oopif_sessions: HashMap<String, OopifSessionInfo>,
}

impl CdpSession {
    pub async fn connect(ws_url: &str) -> Result<Self> {
        let (ws, _) = tokio::time::timeout(Duration::from_secs(5), connect_async(ws_url))
            .await
            .map_err(|_| AutomationError::BrowserCdp(format!("CDP connect timeout ({ws_url})")))?
            .map_err(|e| {
                AutomationError::BrowserCdp(format!("CDP connect failed ({ws_url}): {e}"))
            })?;
        Ok(Self {
            transport: CdpTransport::WebSocket(Box::new(ws)),
            next_id: 1,
            session_id: None,
            domains_enabled: false,
            transport_broken: false,
            events: CdpEventStore::default(),
            oopif_sessions: HashMap::new(),
        })
    }

    /// Creates a CDP session backed by a Chrome/Edge Native Messaging extension bridge
    /// (works for both Bifrost's unpacked extension and the Codex extension compat bridge).
    pub fn from_extension_bridge(client: ExtensionBridgeClient, tab_id: i64) -> Self {
        Self {
            transport: CdpTransport::Extension { client, tab_id },
            next_id: 1,
            session_id: None,
            domains_enabled: false,
            transport_broken: false,
            events: CdpEventStore::default(),
            oopif_sessions: HashMap::new(),
        }
    }

    pub fn is_extension_transport(&self) -> bool {
        matches!(self.transport, CdpTransport::Extension { .. })
    }

    pub(crate) fn extension_bridge(&self) -> Option<(&ExtensionBridgeClient, i64)> {
        match &self.transport {
            CdpTransport::Extension { client, tab_id } => Some((client, *tab_id)),
            CdpTransport::WebSocket(_) => None,
        }
    }

    pub fn is_broken(&self) -> bool {
        self.transport_broken
    }

    pub fn record_cdp_event(&mut self, method: &str, params: &Value) {
        self.events.record(method, params);
    }

    pub fn console_messages(&self) -> &VecDeque<ConsoleEvent> {
        &self.events.console_messages
    }

    pub fn clear_console(&mut self) {
        self.events.console_messages.clear();
    }

    pub fn pending_dialog(&self) -> Option<&DialogEvent> {
        self.events.pending_dialog.as_ref()
    }

    pub fn take_pending_dialog(&mut self) -> Option<DialogEvent> {
        self.events.pending_dialog.take()
    }

    pub fn downloads(&self) -> &VecDeque<DownloadEvent> {
        &self.events.downloads
    }

    pub fn network_responses(&self) -> &VecDeque<NetworkResponseEvent> {
        &self.events.network_responses
    }

    pub fn is_request_loading_finished(&self, request_id: &str) -> bool {
        self.events.is_request_loading_finished(request_id)
    }

    pub fn request_loading_failed(&self, request_id: &str) -> Option<&str> {
        self.events.request_loading_failed(request_id)
    }

    pub fn load_event_seq(&self) -> u64 {
        self.events.load_event_seq
    }

    pub fn console_error_count(&self) -> usize {
        self.events.console_error_count()
    }

    /// Enables the default CDP domains (`Page`, `Runtime`, `DOM`, `Accessibility`, `Log`, `Network`)
    /// once per persistent session so event streams and DOM/AX calls are ready.
    pub async fn enable_default_domains(&mut self) -> Result<()> {
        if self.domains_enabled {
            return Ok(());
        }
        for method in [
            "Page.enable",
            "Runtime.enable",
            "DOM.enable",
            "Accessibility.enable",
            "Log.enable",
            "Network.enable",
        ] {
            if let Err(err) = self.send_command(method, json!({})).await {
                if self.transport_broken {
                    return Err(err);
                }
            }
        }
        self.domains_enabled = true;
        Ok(())
    }

    pub async fn send_browser_command(&mut self, method: &str, params: Value) -> Result<Value> {
        self.send_raw(method, params, None).await
    }

    pub async fn send_session_command(
        &mut self,
        session_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        self.send_raw(method, params, Some(session_id)).await
    }

    pub async fn send_command(&mut self, method: &str, params: Value) -> Result<Value> {
        let sid = self.session_id.clone();
        self.send_raw(method, params, sid.as_deref()).await
    }

    /// Reads any pending CDP event frames arriving within `timeout` without sending a command.
    pub async fn drain_events(&mut self, timeout: Duration) -> Result<usize> {
        let Self {
            transport,
            session_id,
            transport_broken,
            events,
            ..
        } = self;
        let ws = match transport {
            CdpTransport::Extension { client, tab_id } => {
                let Ok(val) = client
                    .call("drainEvents", json!({ "tabId": *tab_id }))
                    .await
                else {
                    return Ok(0);
                };
                let mut count = 0usize;
                let items = val
                    .get("events")
                    .and_then(Value::as_array)
                    .or_else(|| val.as_array());
                if let Some(list) = items {
                    let empty = Value::Null;
                    for item in list {
                        if let Some(method) = item.get("method").and_then(Value::as_str) {
                            let params = item.get("params").unwrap_or(&empty);
                            events.record(method, params);
                            count += 1;
                        }
                    }
                }
                return Ok(count);
            }
            CdpTransport::WebSocket(ws) => ws,
        };
        let deadline = Instant::now() + timeout;
        let mut count = 0usize;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline - now;
            let frame_res = match tokio::time::timeout(remaining, ws.next()).await {
                Ok(Some(item)) => item,
                Ok(None) => {
                    *transport_broken = true;
                    return Err(AutomationError::BrowserCdp(
                        "CDP websocket stream ended while draining events".to_string(),
                    ));
                }
                Err(_) => break,
            };
            let msg = match frame_res {
                Ok(m) => m,
                Err(e) => {
                    *transport_broken = true;
                    return Err(AutomationError::BrowserCdp(format!(
                        "CDP recv failed while draining events: {e}"
                    )));
                }
            };
            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                Message::Ping(p) => {
                    let _ = ws.send(Message::Pong(p)).await;
                    continue;
                }
                Message::Close(_) => {
                    *transport_broken = true;
                    return Err(AutomationError::BrowserCdp(
                        "CDP websocket closed while draining events".to_string(),
                    ));
                }
                _ => continue,
            };
            if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                if record_if_event(events, session_id.as_deref(), &parsed) {
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    async fn send_raw(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value> {
        let Self {
            transport,
            next_id,
            session_id: attached_sid,
            transport_broken,
            events,
            ..
        } = self;

        match transport {
            CdpTransport::Extension { client, tab_id } => {
                match client
                    .call(
                        "executeCdp",
                        json!({
                            "tabId": *tab_id,
                            "method": method,
                            "params": params,
                        }),
                    )
                    .await
                {
                    Ok(val) => Ok(if val.is_null() { json!({}) } else { val }),
                    Err(err) => {
                        if is_extension_session_broken_error(&err) {
                            *transport_broken = true;
                        }
                        Err(err)
                    }
                }
            }
            CdpTransport::WebSocket(ws) => {
                let id = *next_id;
                *next_id += 1;
                let mut payload = json!({
                    "id": id,
                    "method": method,
                    "params": params,
                });
                if let Some(sid) = session_id {
                    payload["sessionId"] = json!(sid);
                }
                if let Err(e) = ws.send(Message::Text(payload.to_string().into())).await {
                    *transport_broken = true;
                    return Err(AutomationError::BrowserCdp(format!(
                        "CDP send '{method}' failed: {e}"
                    )));
                }

                let target_sid = attached_sid.as_deref();
                let fut = async {
                    while let Some(frame) = ws.next().await {
                        let msg = match frame {
                            Ok(m) => m,
                            Err(e) => {
                                *transport_broken = true;
                                return Err(AutomationError::BrowserCdp(format!(
                                    "CDP recv failed for '{method}': {e}"
                                )));
                            }
                        };
                        let text = match msg {
                            Message::Text(t) => t.to_string(),
                            Message::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                            Message::Ping(p) => {
                                let _ = ws.send(Message::Pong(p)).await;
                                continue;
                            }
                            Message::Close(_) => {
                                *transport_broken = true;
                                return Err(AutomationError::BrowserCdp(format!(
                                    "CDP websocket closed while awaiting '{method}'"
                                )));
                            }
                            _ => continue,
                        };
                        let parsed: Value = serde_json::from_str(&text).map_err(|e| {
                            AutomationError::BrowserCdp(format!("invalid CDP JSON frame: {e}"))
                        })?;
                        if parsed.get("id").and_then(Value::as_u64) == Some(id) {
                            if let Some(err) = parsed.get("error") {
                                return Err(AutomationError::BrowserCdp(format!(
                                    "CDP '{method}' error: {err}"
                                )));
                            }
                            return Ok(parsed.get("result").cloned().unwrap_or(Value::Null));
                        }
                        record_if_event(events, target_sid, &parsed);
                    }
                    *transport_broken = true;
                    Err(AutomationError::BrowserCdp(format!(
                        "CDP stream ended before response for '{method}'"
                    )))
                };

                tokio::time::timeout(Duration::from_secs(15), fut)
                    .await
                    .map_err(|_| AutomationError::BrowserCdp(format!("CDP '{method}' timed out")))?
            }
        }
    }

    /// Queries browser-level CDP version (`Browser.getVersion`).
    pub async fn browser_version(&mut self) -> Result<String> {
        let res = self
            .send_browser_command("Browser.getVersion", json!({}))
            .await?;
        Ok(res
            .get("product")
            .and_then(Value::as_str)
            .unwrap_or("Chromium")
            .to_string())
    }

    /// Lists open page targets over a browser-level CDP WebSocket (`DevToolsActivePort`).
    pub async fn list_page_targets(
        &mut self,
        browser_ws_url: &str,
    ) -> Result<Vec<crate::browser::discovery::CdpTargetInfo>> {
        let res = self
            .send_browser_command("Target.getTargets", json!({}))
            .await?;
        let infos = res
            .get("targetInfos")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(infos
            .into_iter()
            .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
            .filter_map(|t| {
                let id = t.get("targetId").and_then(Value::as_str)?.to_string();
                Some(crate::browser::discovery::CdpTargetInfo {
                    id,
                    target_type: "page".to_string(),
                    title: t
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    url: t
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    ws_debugger_url: Some(browser_ws_url.to_string()),
                })
            })
            .collect())
    }

    /// Attaches to a page target via flattened session over a browser-level CDP WebSocket.
    pub async fn attach_to_target(&mut self, target_id: &str) -> Result<()> {
        let res = self
            .send_browser_command(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        let sid = res
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                AutomationError::BrowserCdp(format!(
                    "Target.attachToTarget missing sessionId for target '{target_id}'"
                ))
            })?;
        self.session_id = Some(sid.to_string());
        Ok(())
    }

    pub async fn create_page_target(&mut self, url: &str) -> Result<String> {
        let res = self
            .send_browser_command("Target.createTarget", json!({ "url": url }))
            .await?;
        res.get("targetId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                AutomationError::BrowserCdp("Target.createTarget missing targetId".to_string())
            })
    }

    pub async fn close_page_target(&mut self, target_id: &str) -> Result<()> {
        self.send_browser_command("Target.closeTarget", json!({ "targetId": target_id }))
            .await?;
        Ok(())
    }

    /// Navigates to `url` and waits for page readiness according to `wait_until`
    /// (`"load"`, `"domcontentloaded"`, or `"none"`).
    pub async fn navigate(
        &mut self,
        url: &str,
        wait_until: &str,
        timeout_ms: u64,
    ) -> Result<Value> {
        self.detach_oopif_sessions().await;
        self.enable_default_domains().await?;
        let start_load_seq = self.events.load_event_seq;
        let start_page_load_seq = self.events.page_load_seq;

        let nav = self
            .send_command("Page.navigate", json!({ "url": url }))
            .await?;
        if let Some(err_text) = nav
            .get("errorText")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Err(AutomationError::BrowserCdp(format!(
                "Page.navigate failed for '{url}': {err_text}"
            )));
        }

        let frame_id = nav.get("frameId").cloned().unwrap_or(Value::Null);
        let loader_id = nav.get("loaderId").cloned().unwrap_or(Value::Null);
        let (loaded, ready_state) = self
            .wait_for_load_state(
                wait_until,
                timeout_ms,
                start_load_seq,
                start_page_load_seq,
                !loader_id.is_null(),
            )
            .await;

        Ok(json!({
            "frameId": frame_id,
            "loaderId": loader_id,
            "ready_state": ready_state,
            "loaded": loaded,
            "dialog": self.events.pending_dialog,
            "console_error_count": self.console_error_count(),
        }))
    }

    pub(crate) async fn wait_for_load_state(
        &mut self,
        wait_until: &str,
        timeout_ms: u64,
        start_load_seq: u64,
        start_page_load_seq: u64,
        has_loader: bool,
    ) -> (bool, Option<String>) {
        let mode = wait_until.trim().to_ascii_lowercase();
        let clamped_timeout = if timeout_ms == 0 {
            DEFAULT_NAVIGATE_TIMEOUT_MS
        } else {
            timeout_ms.clamp(MIN_NAVIGATE_TIMEOUT_MS, MAX_NAVIGATE_TIMEOUT_MS)
        };

        let mut loaded = false;
        let mut ready_state: Option<String> = None;

        if mode == "none" {
            let _ = self.drain_events(Duration::from_millis(10)).await;
            return (false, None);
        }

        let want_dom_content = mode == "domcontentloaded";
        let wait_started = Instant::now();
        let deadline = wait_started + Duration::from_millis(clamped_timeout);
        let is_ext = self.is_extension_transport();

        loop {
            let event_fired = if want_dom_content {
                self.events.load_event_seq > start_load_seq
            } else {
                self.events.page_load_seq > start_page_load_seq
            };
            if event_fired {
                loaded = true;
                break;
            }
            if self.events.pending_dialog.is_some() {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline - now;
            let step = remaining.min(Duration::from_millis(80));
            let _ = self
                .drain_events(if is_ext { Duration::ZERO } else { step })
                .await;
            let fired_after_drain = if want_dom_content {
                self.events.load_event_seq > start_load_seq
            } else {
                self.events.page_load_seq > start_page_load_seq
            };
            if fired_after_drain {
                loaded = true;
                break;
            }
            if self.events.pending_dialog.is_some() {
                break;
            }
            if !is_ext && has_loader && wait_started.elapsed() < Duration::from_millis(160) {
                continue;
            }

            if let Ok(state_val) = self.eval_js("document.readyState").await {
                if let Some(state_str) = state_val.as_str() {
                    ready_state = Some(state_str.to_string());
                    let satisfied = if want_dom_content {
                        matches!(state_str, "interactive" | "complete")
                    } else {
                        state_str == "complete"
                    };
                    if satisfied {
                        loaded = true;
                        break;
                    }
                }
            } else if self.transport_broken {
                break;
            }

            if is_ext {
                let sleep_for = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100));
                if sleep_for.is_zero() {
                    break;
                }
                tokio::time::sleep(sleep_for).await;
            }
        }

        if ready_state.is_none() && self.events.pending_dialog.is_none() && !self.transport_broken {
            if let Ok(val) = self.eval_js("document.readyState").await {
                ready_state = val.as_str().map(str::to_string);
            }
        }
        if ready_state.is_none() && loaded {
            ready_state = Some(if want_dom_content {
                "interactive".to_string()
            } else {
                "complete".to_string()
            });
        }
        (loaded, ready_state)
    }

    pub async fn capture_screenshot(&mut self, full_page: bool) -> Result<ScreenshotOutput> {
        let params = if full_page {
            json!({ "format": "png", "captureBeyondViewport": true })
        } else {
            json!({ "format": "png" })
        };
        let res = self.send_command("Page.captureScreenshot", params).await?;
        let data = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| AutomationError::BrowserCdp("missing screenshot data".to_string()))?;
        let (width, height) = decode_png_dimensions_base64(data)
            .map(|(w, h)| (Some(w), Some(h)))
            .unwrap_or((None, None));
        Ok(ScreenshotOutput {
            mime_type: "image/png".to_string(),
            data_base64: data.to_string(),
            width,
            height,
            ..Default::default()
        })
    }

    pub async fn resolve_backend_node_center(
        &mut self,
        backend_node_id: i64,
    ) -> Result<(f64, f64)> {
        self.resolve_backend_node_center_in_session(backend_node_id, None, (0.0, 0.0))
            .await
    }

    pub async fn focus_backend_node(&mut self, backend_node_id: i64) -> Result<()> {
        self.focus_backend_node_in_session(backend_node_id, None)
            .await
    }

    pub async fn click_point(
        &mut self,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
    ) -> Result<()> {
        if Box::pin(self.ensure_visible_for_mouse_input()).await? {
            Box::pin(self.dispatch_cdp_mouse_click(x, y, button, click_count)).await
        } else {
            Box::pin(self.dispatch_dom_click_at_point(x, y, button, click_count))
                .await
                .map(|_| ())
        }
    }

    pub(crate) async fn dispatch_cdp_mouse_click(
        &mut self,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
    ) -> Result<()> {
        let btn = match button {
            MouseButton::Left => "left",
            MouseButton::Right => "right",
            MouseButton::Middle => "middle",
        };
        self.send_command(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y }),
        )
        .await?;
        for count in 1..=click_count.max(1) {
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mousePressed",
                    "x": x,
                    "y": y,
                    "button": btn,
                    "clickCount": count
                }),
            )
            .await?;
            self.send_command(
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": x,
                    "y": y,
                    "button": btn,
                    "clickCount": count
                }),
            )
            .await?;
        }
        Ok(())
    }

    /// Returns `true` only when `document.visibilityState` explicitly reports `"hidden"`.
    pub(crate) async fn is_document_hidden(&mut self) -> Result<bool> {
        match self.eval_js("document.visibilityState").await {
            Ok(val) => Ok(val.as_str() == Some("hidden")),
            Err(err) if self.transport_broken => Err(err),
            Err(_) => Ok(false),
        }
    }

    /// Ensures the target page is visible before sending compositor-backed `Input.dispatchMouseEvent`.
    /// When a tab is backgrounded (`visibilityState === "hidden"`), calls `Page.bringToFront` once
    /// and re-checks visibility briefly so Chromium resumes the compositor instead of stalling ~5s
    /// and silently dropping mouse clicks. Returns `Ok(false)` if the page remains hidden (e.g.
    /// screen locked or minimized browser window) so callers can use a DOM event fallback.
    pub(crate) async fn ensure_visible_for_mouse_input(&mut self) -> Result<bool> {
        if !self.is_document_hidden().await? {
            return Ok(true);
        }
        if let Err(err) = self.send_command("Page.bringToFront", json!({})).await {
            if self.transport_broken {
                return Err(err);
            }
        }
        for attempt in 0..3 {
            if !self.is_document_hidden().await? {
                return Ok(true);
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }
        Ok(false)
    }

    pub(crate) async fn dispatch_dom_click_at_point(
        &mut self,
        x: f64,
        y: f64,
        button: MouseButton,
        click_count: u32,
    ) -> Result<Value> {
        let sx = if x.is_finite() { x } else { 0.0 };
        let sy = if y.is_finite() { y } else { 0.0 };
        let btn_code = mouse_button_dom_code(button);
        let count = click_count.max(1);
        let expr = format!(
            "(() => {{\
                function deepElementFromPoint(root, px, py) {{\
                    if (!root || typeof root.elementFromPoint !== 'function') return null;\
                    let hit = root.elementFromPoint(px, py);\
                    let depth = 0;\
                    while (hit && hit.shadowRoot && depth < 16) {{\
                        const inner = typeof hit.shadowRoot.elementFromPoint === 'function'\
                            ? hit.shadowRoot.elementFromPoint(px, py)\
                            : null;\
                        if (!inner || inner === hit) break;\
                        hit = inner;\
                        depth++;\
                    }}\
                    return hit;\
                }}\
                const el = deepElementFromPoint(document, {sx}, {sy});\
                if (!el) return {{ found: false, reason: 'no DOM element at coordinates' }};\
                return ({DOM_CLICK_ELEMENT_JS}).call(el, {sx}, {sy}, {btn_code}, {count});\
            }})()"
        );
        let val = self.eval_js(&expr).await?;
        if val.get("found").and_then(Value::as_bool) != Some(true) {
            let reason = val
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("target element not found");
            return Err(AutomationError::BrowserCdp(format!(
                "tab is hidden (visibilityState='hidden') and DOM click fallback at ({sx}, {sy}) failed: {reason}"
            )));
        }
        Ok(val)
    }

    pub async fn insert_text(&mut self, text: &str) -> Result<()> {
        self.send_command("Input.insertText", json!({ "text": text }))
            .await?;
        Ok(())
    }

    pub async fn press_key(&mut self, chord: &KeyChord) -> Result<()> {
        let modifiers = chord.modifiers.cdp_mask();
        let mut down_params = json!({
            "type": "keyDown",
            "modifiers": modifiers,
            "key": chord.dom_key,
            "code": chord.dom_code,
            "windowsVirtualKeyCode": chord.virtual_key_code,
            "nativeVirtualKeyCode": chord.virtual_key_code,
        });
        if let Some(text) = &chord.text {
            down_params["text"] = json!(text);
            down_params["unmodifiedText"] = json!(text);
        }
        self.send_command("Input.dispatchKeyEvent", down_params)
            .await?;
        self.send_command(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "modifiers": modifiers,
                "key": chord.dom_key,
                "code": chord.dom_code,
                "windowsVirtualKeyCode": chord.virtual_key_code,
                "nativeVirtualKeyCode": chord.virtual_key_code,
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn scroll(&mut self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<()> {
        // Chrome/Edge `chrome.debugger.sendCommand` stalls indefinitely on `mouseWheel`
        // compositor ACKs for unfocused/background windows on macOS, triggering a 10s CDP timeout
        // and forced debugger detach. Scroll the nearest scrollable container under (x, y) or
        // the viewport directly over extension transport.
        if self.is_extension_transport() {
            let sx = if x.is_finite() { x } else { 0.0 };
            let sy = if y.is_finite() { y } else { 0.0 };
            let sdx = if delta_x.is_finite() { delta_x } else { 0.0 };
            let sdy = if delta_y.is_finite() { delta_y } else { 0.0 };
            let expr = format!(
                "(() => {{\
                    const x = {sx}, y = {sy}, dx = {sdx}, dy = {sdy};\
                    let el = document.elementFromPoint ? document.elementFromPoint(x, y) : null;\
                    while (el && el !== document.body && el !== document.documentElement) {{\
                        const st = window.getComputedStyle ? window.getComputedStyle(el) : null;\
                        const canY = dy !== 0 && el.scrollHeight > el.clientHeight && st && /(auto|scroll|overlay)/.test(st.overflowY || '');\
                        const canX = dx !== 0 && el.scrollWidth > el.clientWidth && st && /(auto|scroll|overlay)/.test(st.overflowX || '');\
                        if (canY || canX) {{\
                            const bx = el.scrollLeft, by = el.scrollTop;\
                            el.scrollBy({{ left: dx, top: dy, behavior: 'instant' }});\
                            if (el.scrollLeft !== bx || el.scrollTop !== by) return true;\
                        }}\
                        el = el.parentElement;\
                    }}\
                    window.scrollBy({{ left: dx, top: dy, behavior: 'instant' }});\
                    return true;\
                }})()"
            );
            self.eval_js(&expr).await?;
            return Ok(());
        }
        self.send_command(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseWheel",
                "x": x,
                "y": y,
                "deltaX": delta_x,
                "deltaY": delta_y
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn eval_js(&mut self, expression: &str) -> Result<Value> {
        let res = self
            .send_command(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(AutomationError::BrowserCdp(format!(
                "JavaScript exception: {exc}"
            )));
        }
        Ok(res
            .pointer("/result/value")
            .cloned()
            .unwrap_or_else(|| res.get("result").cloned().unwrap_or(Value::Null)))
    }
}

fn is_extension_session_broken_error(err: &AutomationError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("debugger unattached")
        || msg.contains("debugger is not attached")
        || msg.contains("chrome_debugger_detached")
        || msg.contains("not part of browser session")
        || msg.contains("is not active")
        || msg.contains("extension bridge unreachable")
        || msg.contains("extension bridge connect timeout")
        || msg.contains("extension bridge closed without response")
}

fn record_if_event(
    events: &mut CdpEventStore,
    attached_session_id: Option<&str>,
    parsed: &Value,
) -> bool {
    if parsed.get("id").is_some() {
        return false;
    }
    let Some(method) = parsed.get("method").and_then(Value::as_str) else {
        return false;
    };
    if let (Some(my_sid), Some(ev_sid)) = (
        attached_session_id,
        parsed.get("sessionId").and_then(Value::as_str),
    ) {
        if my_sid != ev_sid {
            return false;
        }
    }
    let empty = Value::Null;
    let params = parsed.get("params").unwrap_or(&empty);
    events.record(method, params);
    true
}

pub fn decode_png_dimensions_base64(data_base64: &str) -> Option<(u32, u32)> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.trim())
        .ok()?;
    decode_png_dimensions(&bytes)
}

pub fn decode_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 {
        return None;
    }
    if &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((width, height))
}

pub fn quad_center(quad: &[Value]) -> Result<(f64, f64)> {
    if quad.len() < 8 {
        return Err(AutomationError::BrowserCdp(
            "box model quad must contain at least 8 numbers".to_string(),
        ));
    }
    let xs = [
        quad[0].as_f64().unwrap_or(0.0),
        quad[2].as_f64().unwrap_or(0.0),
        quad[4].as_f64().unwrap_or(0.0),
        quad[6].as_f64().unwrap_or(0.0),
    ];
    let ys = [
        quad[1].as_f64().unwrap_or(0.0),
        quad[3].as_f64().unwrap_or(0.0),
        quad[5].as_f64().unwrap_or(0.0),
        quad[7].as_f64().unwrap_or(0.0),
    ];
    Ok((xs.iter().sum::<f64>() / 4.0, ys.iter().sum::<f64>() / 4.0))
}

pub fn quad_rect(quad: &[Value]) -> Result<AxRect> {
    if quad.len() < 8 {
        return Err(AutomationError::BrowserCdp(
            "box model quad must contain at least 8 numbers".to_string(),
        ));
    }
    let xs = [
        quad[0].as_f64().unwrap_or(0.0),
        quad[2].as_f64().unwrap_or(0.0),
        quad[4].as_f64().unwrap_or(0.0),
        quad[6].as_f64().unwrap_or(0.0),
    ];
    let ys = [
        quad[1].as_f64().unwrap_or(0.0),
        quad[3].as_f64().unwrap_or(0.0),
        quad[5].as_f64().unwrap_or(0.0),
        quad[7].as_f64().unwrap_or(0.0),
    ];
    let min_x = xs.iter().copied().fold(f64::INFINITY, f64::min);
    let max_x = xs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min_y = ys.iter().copied().fold(f64::INFINITY, f64::min);
    let max_y = ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Ok(AxRect {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_store_captures_console_dialog_download_load_and_bounds_cap() {
        let mut store = CdpEventStore::default();
        store.record(
            "Runtime.consoleAPICalled",
            &json!({
                "type": "warning",
                "args": [{ "value": "deprecated" }, { "value": 42 }],
                "timestamp": 1700000000000.0,
                "stackTrace": { "callFrames": [{ "url": "https://a.test/app.js", "lineNumber": 12 }] }
            }),
        );
        store.record(
            "Log.entryAdded",
            &json!({
                "entry": {
                    "level": "error",
                    "text": "Failed to load resource",
                    "timestamp": 1700000001000.0,
                    "url": "https://a.test/missing.png",
                    "lineNumber": 0
                }
            }),
        );
        store.record(
            "Runtime.exceptionThrown",
            &json!({
                "timestamp": 1700000002000.0,
                "exceptionDetails": {
                    "text": "Uncaught",
                    "url": "https://a.test/main.js",
                    "lineNumber": 88,
                    "exception": { "description": "TypeError: boom" }
                }
            }),
        );
        assert_eq!(store.console_messages.len(), 3);
        assert_eq!(store.console_messages[0].level, "warn");
        assert_eq!(store.console_messages[0].text, "deprecated 42");
        assert_eq!(store.console_messages[0].line, Some(12));
        assert_eq!(store.console_error_count(), 2);
        assert_eq!(store.console_messages[2].text, "TypeError: boom");

        // Dialog opening & closing
        store.record(
            "Page.javascriptDialogOpening",
            &json!({
                "type": "prompt",
                "message": "Enter code",
                "defaultPrompt": "1234",
                "url": "https://a.test/"
            }),
        );
        let dlg = store.pending_dialog.as_ref().expect("pending dialog");
        assert_eq!(dlg.dialog_type, "prompt");
        assert_eq!(dlg.default_prompt.as_deref(), Some("1234"));
        store.record("Page.javascriptDialogClosed", &json!({ "result": true }));
        assert!(store.pending_dialog.is_none());

        // Download lifecycle
        store.record(
            "Browser.downloadWillBegin",
            &json!({
                "guid": "dl-1",
                "url": "https://a.test/file.zip",
                "suggestedFilename": "file.zip"
            }),
        );
        store.record(
            "Browser.downloadProgress",
            &json!({ "guid": "dl-1", "state": "completed" }),
        );
        assert_eq!(store.downloads.len(), 1);
        assert_eq!(store.downloads[0].state, "completed");
        assert_eq!(store.downloads[0].suggested_filename, "file.zip");

        // Load events
        store.record("Page.domContentEventFired", &json!({}));
        assert_eq!(store.load_event_seq, 1);
        assert_eq!(store.page_load_seq, 0);
        store.record("Page.loadEventFired", &json!({}));
        assert_eq!(store.load_event_seq, 2);
        assert_eq!(store.page_load_seq, 1);

        // Network response capture + ring buffer cap at 200
        store.record(
            "Network.responseReceived",
            &json!({
                "requestId": "req-1",
                "timestamp": 1700000003000.0,
                "response": {
                    "url": "https://a.test/api/items",
                    "status": 200,
                    "mimeType": "application/json"
                }
            }),
        );
        assert_eq!(store.network_responses.len(), 1);
        assert_eq!(store.network_responses[0].request_id, "req-1");
        assert_eq!(store.network_responses[0].status, 200);
        assert_eq!(store.network_responses[0].mime_type, "application/json");
        for i in 0..(MAX_EVENT_BUFFER + 10) {
            store.record(
                "Network.responseReceived",
                &json!({
                    "requestId": format!("r-{i}"),
                    "response": { "url": format!("https://a.test/{i}"), "status": 200, "mimeType": "text/plain" }
                }),
            );
        }
        assert_eq!(store.network_responses.len(), MAX_EVENT_BUFFER);
        assert_eq!(
            store.network_responses.back().unwrap().request_id,
            format!("r-{}", MAX_EVENT_BUFFER + 9)
        );

        // Network.loadingFinished and Network.loadingFailed tracking + dedup + cap
        store.record("Network.loadingFinished", &json!({ "requestId": "req-1" }));
        store.record("Network.loadingFinished", &json!({ "requestId": "req-1" }));
        assert!(store.is_request_loading_finished("req-1"));
        assert!(!store.is_request_loading_finished("req-missing"));
        assert_eq!(store.network_finished.len(), 1);
        store.record(
            "Network.loadingFailed",
            &json!({ "requestId": "req-err", "errorText": "net::ERR_ABORTED" }),
        );
        store.record(
            "Network.loadingFailed",
            &json!({ "requestId": "req-err", "errorText": "net::ERR_FAILED" }),
        );
        assert_eq!(
            store.request_loading_failed("req-err"),
            Some("net::ERR_FAILED")
        );
        for i in 0..(MAX_EVENT_BUFFER * 2 + 5) {
            store.record(
                "Network.loadingFinished",
                &json!({ "requestId": format!("fin-{i}") }),
            );
            store.record(
                "Network.loadingFailed",
                &json!({ "requestId": format!("fail-{i}") }),
            );
        }
        assert_eq!(store.network_finished.len(), MAX_EVENT_BUFFER * 2);
        assert_eq!(store.network_failed.len(), MAX_EVENT_BUFFER * 2);

        // Ring buffer cap at 200
        for i in 0..(MAX_EVENT_BUFFER + 25) {
            store.record(
                "Runtime.consoleAPICalled",
                &json!({ "type": "log", "args": [{ "value": format!("msg-{i}") }] }),
            );
        }
        assert_eq!(store.console_messages.len(), MAX_EVENT_BUFFER);
        assert_eq!(
            store.console_messages.back().unwrap().text,
            format!("msg-{}", MAX_EVENT_BUFFER + 24)
        );
    }

    #[test]
    fn decodes_png_ihdr_and_computes_quad_geometry() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1280u32.to_be_bytes());
        png.extend_from_slice(&720u32.to_be_bytes());
        let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
        assert_eq!(decode_png_dimensions_base64(&encoded), Some((1280, 720)));
        assert_eq!(decode_png_dimensions_base64("not-a-png"), None);

        let quad = vec![
            json!(10.0),
            json!(20.0),
            json!(110.0),
            json!(20.0),
            json!(110.0),
            json!(60.0),
            json!(10.0),
            json!(60.0),
        ];
        assert_eq!(quad_center(&quad).unwrap(), (60.0, 40.0));
        assert_eq!(
            quad_rect(&quad).unwrap(),
            AxRect {
                x: 10.0,
                y: 20.0,
                width: 100.0,
                height: 40.0
            }
        );
        assert!(quad_center(&[json!(1.0)]).is_err());
        assert!(quad_rect(&[json!(1.0)]).is_err());
    }
}
