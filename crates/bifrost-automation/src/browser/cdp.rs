use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
    MaybeTlsStream, WebSocketStream,
};

use crate::ax::AxRect;
pub use crate::browser::cdp_actions::parse_cdp_ax_tree;
pub(crate) use crate::browser::cdp_dom::{
    DEEP_ELEMENT_FROM_POINT_JS, DOM_CLICK_ELEMENT_JS, READ_SCROLL_POS_AT_POINT_JS, SCROLL_CHAIN_JS,
    SCROLL_DOM_AT_POINT_JS,
};
pub(crate) use crate::browser::cdp_events::CdpEventStore;
pub use crate::browser::cdp_events::{
    normalize_console_level, ConsoleEvent, DialogEvent, DownloadEvent, NetworkResponseEvent,
    OopifSessionInfo, MAX_EVENT_BUFFER,
};
use crate::browser::extension::ExtensionBridgeClient;
use crate::computer::{MouseButton, ScreenshotOutput};
use crate::config::{AutomationError, Result};
use crate::keymap::KeyChord;

const DEFAULT_NAVIGATE_TIMEOUT_MS: u64 = 15_000;
const MIN_NAVIGATE_TIMEOUT_MS: u64 = 500;
const MAX_NAVIGATE_TIMEOUT_MS: u64 = 60_000;
/// Raised WebSocket limits so large flat-document `Accessibility.getFullAXTree` frames
/// (often 25-45 MiB on changelog/spec pages) do not abort at tungstenite's 16 MiB default.
pub const CDP_WS_MAX_MESSAGE_SIZE: usize = 128 * 1024 * 1024;
pub const CDP_WS_MAX_FRAME_SIZE: usize = 128 * 1024 * 1024;

pub(crate) fn cdp_websocket_config() -> WebSocketConfig {
    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(CDP_WS_MAX_MESSAGE_SIZE);
    cfg.max_frame_size = Some(CDP_WS_MAX_FRAME_SIZE);
    cfg
}

pub(crate) fn target_crashed_error(method: &str, reason: Option<&str>) -> AutomationError {
    let detail = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("renderer process crashed");
    AutomationError::coded(
        "TARGET_CRASHED",
        "browser_cdp",
        format!("browser tab target crashed during '{method}': {detail}"),
        "The browser tab renderer crashed. Reload the tab (`browser reload`), navigate to another URL, or close and open a new tab (`browser close-tab` + `browser open-tab`).",
        false,
        Some(json!({ "method": method, "reason": detail })),
    )
}

pub(crate) fn cdp_editing_commands(chord: &KeyChord) -> Option<&'static [&'static str]> {
    if chord.modifiers.alt || (chord.modifiers.meta == chord.modifiers.ctrl) {
        return None;
    }
    match (chord.dom_code.as_str(), chord.modifiers.shift) {
        ("KeyA", false) => Some(&["selectAll"]),
        ("KeyC", false) => Some(&["copy"]),
        ("KeyV", false) => Some(&["paste"]),
        ("KeyX", false) => Some(&["cut"]),
        ("KeyZ", false) => Some(&["undo"]),
        ("KeyZ", true) | ("KeyY", false) => Some(&["redo"]),
        _ => None,
    }
}

pub(crate) fn mouse_button_dom_code(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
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
    attached_target_id: Option<String>,
    domains_enabled: bool,
    enabled_domains: HashSet<String>,
    transport_broken: bool,
    tolerate_target_crash: bool,
    pub(crate) event_stream_supported: bool,
    pub(crate) disabled_domains: Vec<String>,
    pub(crate) events: CdpEventStore,
    pub(crate) oopif_sessions: HashMap<String, OopifSessionInfo>,
    pub(crate) configured_download_dir: Option<String>,
    pub(crate) download_dir_applied: Option<bool>,
    pub(crate) download_dir_warning: Option<String>,
    pub(crate) active_emulation: Value,
}

impl CdpSession {
    pub async fn connect(ws_url: &str) -> Result<Self> {
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(5),
            connect_async_with_config(ws_url, Some(cdp_websocket_config()), false),
        )
        .await
        .map_err(|_| AutomationError::BrowserCdp(format!("CDP connect timeout ({ws_url})")))?
        .map_err(|e| AutomationError::BrowserCdp(format!("CDP connect failed ({ws_url}): {e}")))?;
        Ok(Self {
            transport: CdpTransport::WebSocket(Box::new(ws)),
            next_id: 1,
            session_id: None,
            attached_target_id: None,
            domains_enabled: false,
            enabled_domains: HashSet::new(),
            transport_broken: false,
            tolerate_target_crash: false,
            event_stream_supported: true,
            disabled_domains: Vec::new(),
            events: CdpEventStore::default(),
            oopif_sessions: HashMap::new(),
            configured_download_dir: None,
            download_dir_applied: None,
            download_dir_warning: None,
            active_emulation: json!({}),
        })
    }

    /// Creates a CDP session backed by a Chrome/Edge Native Messaging extension bridge
    /// (works for both Bifrost's unpacked extension and the Codex extension compat bridge).
    pub fn from_extension_bridge(client: ExtensionBridgeClient, tab_id: i64) -> Self {
        let event_stream_supported =
            client.mode != crate::browser::extension::BridgeProtocolMode::CodexCompat;
        Self {
            transport: CdpTransport::Extension { client, tab_id },
            next_id: 1,
            session_id: None,
            attached_target_id: None,
            domains_enabled: false,
            enabled_domains: HashSet::new(),
            transport_broken: false,
            tolerate_target_crash: false,
            event_stream_supported,
            disabled_domains: Vec::new(),
            events: CdpEventStore::default(),
            oopif_sessions: HashMap::new(),
            configured_download_dir: None,
            download_dir_applied: None,
            download_dir_warning: None,
            active_emulation: json!({}),
        }
    }

    pub fn is_extension_transport(&self) -> bool {
        matches!(self.transport, CdpTransport::Extension { .. })
    }

    pub fn supports_oopif_sessions(&self) -> bool {
        match &self.transport {
            CdpTransport::WebSocket(_) => true,
            CdpTransport::Extension { client, .. } => {
                client.mode == crate::browser::extension::BridgeProtocolMode::Bifrost
            }
        }
    }

    pub fn domains_enabled(&self) -> bool {
        self.domains_enabled
    }

    pub fn is_domain_enabled(&self, domain: &str) -> bool {
        self.enabled_domains.contains(domain)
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

    pub fn is_target_crashed(&self) -> bool {
        self.events.target_crashed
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

    pub fn network_requests(&self) -> &VecDeque<crate::browser::cdp_events::NetworkRequestRecord> {
        &self.events.network_requests
    }

    pub fn clear_network_requests(&mut self) {
        self.events.network_requests.clear();
        self.events.network_responses.clear();
        self.events.network_failed.clear();
        self.events.network_finished.clear();
    }

    pub fn capture_window_json(&self) -> Value {
        self.events.capture_window_json(self.event_stream_supported)
    }

    pub fn in_flight_request_count(&self) -> usize {
        self.events.in_flight_request_count()
    }

    pub fn last_network_activity(&self) -> Option<Instant> {
        self.events.last_network_activity()
    }

    pub(crate) fn prune_stale_network_inflight(&mut self, max_age: Duration) {
        self.events.prune_stale_inflight(max_age);
    }

    pub(crate) fn clear_network_inflight(&mut self) {
        self.events.clear_network_inflight();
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

    /// Enables a single CDP domain once per persistent session (idempotent).
    /// Non-fatal CDP errors are recorded in `disabled_domains` without breaking the session.
    pub async fn ensure_domain_enabled(&mut self, domain: &str) -> Result<()> {
        if self.enabled_domains.contains(domain)
            || self.disabled_domains.iter().any(|d| d == domain)
        {
            return Ok(());
        }
        let method = format!("{domain}.enable");
        let sid = self.session_id.clone();
        match self
            .send_raw_once(&method, json!({}), sid.as_deref(), Duration::from_secs(15))
            .await
        {
            Ok(_) => {
                self.enabled_domains.insert(domain.to_string());
                Ok(())
            }
            Err(err) => {
                if self.transport_broken {
                    return Err(err);
                }
                self.disabled_domains.push(domain.to_string());
                Ok(())
            }
        }
    }

    /// Enables the default CDP domains (`Page`, `Runtime`, `DOM`, `Accessibility`, `Log`, `Network`)
    /// once per persistent session when live event streams are supported (Direct CDP / Bifrost
    /// native extension). In `CodexCompat` mode (`event_stream_supported == false`), avoids the
    /// 6-call serial `*.enable` burst and relies on direct on-demand CDP execution.
    pub async fn enable_default_domains(&mut self) -> Result<()> {
        if self.domains_enabled || !self.event_stream_supported {
            return Ok(());
        }
        for domain in [
            "Inspector",
            "Page",
            "Runtime",
            "DOM",
            "Accessibility",
            "Log",
            "Network",
        ] {
            self.ensure_domain_enabled(domain).await?;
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

    pub async fn send_command_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let sid = self.session_id.clone();
        self.send_raw_with_timeout(method, params, sid.as_deref(), timeout)
            .await
    }

    /// Reads any pending CDP event frames arriving within `timeout` without sending a command.
    pub async fn drain_events(&mut self, timeout: Duration) -> Result<usize> {
        let Self {
            transport,
            session_id,
            attached_target_id,
            transport_broken,
            event_stream_supported,
            events,
            ..
        } = self;
        if events.target_crashed {
            *transport_broken = true;
            return Err(target_crashed_error(
                "drain_events",
                events.target_crash_reason.as_deref(),
            ));
        }
        let ws = match transport {
            CdpTransport::Extension { client, tab_id } => {
                let val = match client
                    .call("drainEvents", json!({ "tabId": *tab_id }))
                    .await
                {
                    Ok(v) => v,
                    Err(e) => {
                        let lower = e.to_string().to_ascii_lowercase();
                        if lower.contains("unsupported")
                            || lower.contains("unknown method")
                            || lower.contains("not implemented")
                        {
                            *event_stream_supported = false;
                        }
                        return Ok(0);
                    }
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
                if events.target_crashed {
                    *transport_broken = true;
                    return Err(target_crashed_error(
                        "drain_events",
                        events.target_crash_reason.as_deref(),
                    ));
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
                if record_if_event(
                    events,
                    session_id.as_deref(),
                    attached_target_id.as_deref(),
                    &parsed,
                ) {
                    count += 1;
                    if events.target_crashed {
                        *transport_broken = true;
                        return Err(target_crashed_error(
                            "drain_events",
                            events.target_crash_reason.as_deref(),
                        ));
                    }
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
        self.send_raw_with_timeout(method, params, session_id, Duration::from_secs(15))
            .await
    }

    async fn send_raw_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value> {
        let first = self
            .send_raw_once(method, params.clone(), session_id, timeout)
            .await;
        match first {
            Ok(val) => Ok(val),
            Err(err)
                if !self.transport_broken
                    && !self.event_stream_supported
                    && session_id.is_none()
                    && !method.ends_with(".enable")
                    && is_domain_not_enabled_error(&err) =>
            {
                if let Some(domain) = method.split('.').next().filter(|d| !d.is_empty()) {
                    if !self.enabled_domains.contains(domain)
                        && !self.disabled_domains.iter().any(|d| d == domain)
                    {
                        self.ensure_domain_enabled(domain).await?;
                        if self.enabled_domains.contains(domain) {
                            return self
                                .send_raw_once(method, params, session_id, timeout)
                                .await;
                        }
                    }
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    async fn send_raw_once(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value> {
        let Self {
            transport,
            next_id,
            session_id: attached_sid,
            attached_target_id,
            transport_broken,
            tolerate_target_crash,
            events,
            ..
        } = self;
        if events.target_crashed && (!*tolerate_target_crash || events.target_closed) {
            *transport_broken = true;
            return Err(target_crashed_error(
                method,
                events.target_crash_reason.as_deref(),
            ));
        }

        match transport {
            CdpTransport::Extension { client, tab_id } => {
                let mut call_params = json!({
                    "tabId": *tab_id,
                    "method": method,
                    "params": params,
                });
                if let Some(sid) = session_id {
                    call_params["sessionId"] = json!(sid);
                }
                if timeout > Duration::from_secs(15) {
                    call_params["timeoutMs"] = json!(timeout.as_millis() as u64);
                }
                match client
                    .call_with_timeout("executeCdp", call_params, timeout)
                    .await
                {
                    Ok(val) => {
                        if let Some(dialog_params) =
                            val.get("__bifrost_dialog_opened").filter(|v| !v.is_null())
                        {
                            events.record("Page.javascriptDialogOpening", dialog_params);
                            return match method {
                                "Input.dispatchMouseEvent" | "Input.dispatchKeyEvent" => {
                                    Ok(json!({}))
                                }
                                "Runtime.evaluate" | "Runtime.callFunctionOn" => Err(
                                    AutomationError::BrowserCdp(
                                        "JavaScript dialog opened; use handle_dialog before resuming"
                                            .into(),
                                    ),
                                ),
                                _ => Ok(json!({})),
                            };
                        }
                        Ok(if val.is_null() { json!({}) } else { val })
                    }
                    Err(err) => {
                        let lower = err.to_string().to_ascii_lowercase();
                        if lower.contains("target crashed")
                            || lower.contains("tab crashed")
                            || lower.contains("renderer crashed")
                        {
                            events.target_crashed = true;
                            events.target_crash_reason = Some(err.to_string());
                            *transport_broken = true;
                            return Err(target_crashed_error(method, Some(&err.to_string())));
                        }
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
                let our_target_id = attached_target_id.as_deref();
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
                                let err_str = err.to_string();
                                let lower = err_str.to_ascii_lowercase();
                                if lower.contains("target crashed")
                                    || lower.contains("renderer crashed")
                                {
                                    events.target_crashed = true;
                                    events.target_crash_reason = Some(err_str.clone());
                                    *transport_broken = true;
                                    return Err(target_crashed_error(method, Some(&err_str)));
                                }
                                return Err(AutomationError::BrowserCdp(format!(
                                    "CDP '{method}' error: {err}"
                                )));
                            }
                            return Ok(parsed.get("result").cloned().unwrap_or(Value::Null));
                        }
                        // A modal dialog suspends the triggering input response.
                        // Yield to handle_dialog. The late reply has its own ID.
                        if record_if_event(events, target_sid, our_target_id, &parsed) {
                            if events.target_crashed
                                && (!*tolerate_target_crash || events.target_closed)
                            {
                                *transport_broken = true;
                                return Err(target_crashed_error(
                                    method,
                                    events.target_crash_reason.as_deref(),
                                ));
                            }
                            if parsed["method"] == "Page.javascriptDialogOpening" {
                                match method {
                                    "Input.dispatchMouseEvent" | "Input.dispatchKeyEvent" => {
                                        return Ok(json!({}))
                                    }
                                    "Runtime.evaluate" | "Runtime.callFunctionOn" => {
                                        return Err(AutomationError::BrowserCdp(
                                            "JavaScript dialog opened; use handle_dialog before resuming"
                                                .into(),
                                        ))
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    *transport_broken = true;
                    Err(AutomationError::BrowserCdp(format!(
                        "CDP stream ended before response for '{method}'"
                    )))
                };

                tokio::time::timeout(timeout, fut)
                    .await
                    .map_err(|_| AutomationError::BrowserCdp(format!("CDP '{method}' timed out")))?
            }
        }
    }

    /// Queries browser-level CDP version (`Browser.getVersion`).
    pub async fn browser_version(&mut self) -> Result<String> {
        Ok(self.browser_version_info().await?.0)
    }

    /// Queries `(product, userAgent)` from browser-level CDP `Browser.getVersion`.
    pub async fn browser_version_info(&mut self) -> Result<(String, String)> {
        let res = self
            .send_browser_command("Browser.getVersion", json!({}))
            .await?;
        let product = res
            .get("product")
            .and_then(Value::as_str)
            .unwrap_or("Chromium")
            .to_string();
        let user_agent = res
            .get("userAgent")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok((product, user_agent))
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
        self.attached_target_id = Some(target_id.to_string());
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

    /// Prepares a session for in-place recovery (`Page.reload` / `Page.navigate`) on a
    /// potentially crashed tab by enabling `Page` and probing `Inspector` while tolerating
    /// Chrome's initial replayed `Inspector.targetCrashed` event. Returns `true` if a
    /// pre-existing renderer crash was observed.
    pub(crate) async fn prepare_crash_recovery(&mut self) -> Result<bool> {
        let mut saw_crash = self.events.target_crashed;
        if !self.events.target_closed {
            self.events.clear_target_crashed();
            self.transport_broken = false;
        }
        self.tolerate_target_crash = true;
        let prep_res = if self.event_stream_supported {
            // Probe `Inspector.enable` first: it is handled in Chrome's browser process and
            // immediately replays `Inspector.targetCrashed` on a dead renderer without hanging.
            // Skip `Page.enable` when crashed because `Page.enable` is renderer-bound and would
            // stall until timeout; `Page.reload` / `Page.navigate` will revive the renderer first.
            let insp_res = self.ensure_domain_enabled("Inspector").await;
            if self.events.target_crashed {
                saw_crash = true;
            }
            if insp_res.is_ok() && !saw_crash {
                self.ensure_domain_enabled("Page").await
            } else {
                insp_res
            }
        } else {
            Ok(())
        };
        if self.events.target_crashed {
            saw_crash = true;
        }
        self.tolerate_target_crash = false;
        prep_res?;
        if saw_crash && !self.events.target_closed {
            self.events.clear_target_crashed();
            self.transport_broken = false;
        }
        Ok(saw_crash)
    }

    pub(crate) async fn send_crash_recovery_command(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<(Value, bool)> {
        self.tolerate_target_crash = true;
        let res = self
            .send_command_with_timeout(method, params, timeout)
            .await;
        let saw_crash = self.events.target_crashed;
        self.tolerate_target_crash = false;
        let val = res?;
        if saw_crash && !self.events.target_closed {
            self.events.clear_target_crashed();
            self.transport_broken = false;
        }
        Ok((val, saw_crash))
    }

    pub(crate) async fn finish_crash_recovery_domains(
        &mut self,
        saw_crash: bool,
        re_enable_now: bool,
    ) -> Result<()> {
        if saw_crash {
            self.domains_enabled = false;
            self.enabled_domains.clear();
            self.disabled_domains.clear();
        }
        if re_enable_now && !self.is_broken() {
            self.enable_default_domains().await?;
        }
        Ok(())
    }

    /// Dispatches a raw CDP recovery command (`Page.reload` / `Page.navigate`) that can
    /// revive a crashed tab in-place without tripping on Chrome's initial crash replay.
    pub(crate) async fn send_crash_recovery_cdp(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let mut saw_crash = self.prepare_crash_recovery().await?;
        let start_load_seq = self.events.load_event_seq;
        let start_page_load_seq = self.events.page_load_seq;
        let start_reloaded_seq = self.events.reloaded_after_crash_seq;
        let (val, cmd_saw_crash) = self
            .send_crash_recovery_command(method, params, Duration::from_secs(15))
            .await?;
        saw_crash |= cmd_saw_crash;
        if saw_crash {
            let (loaded, _) = self
                .wait_for_load_state_with_recovery(
                    "domcontentloaded",
                    10_000,
                    start_load_seq,
                    start_page_load_seq,
                    true,
                    true,
                    start_reloaded_seq,
                )
                .await;
            self.finish_crash_recovery_domains(true, loaded).await?;
        } else {
            self.finish_crash_recovery_domains(false, !self.domains_enabled)
                .await?;
        }
        Ok(val)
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
        self.clear_network_inflight();
        let mut saw_crash = self.prepare_crash_recovery().await?;
        let start_load_seq = self.events.load_event_seq;
        let start_page_load_seq = self.events.page_load_seq;
        let start_reloaded_seq = self.events.reloaded_after_crash_seq;

        let nav_cmd_timeout = Duration::from_millis(if timeout_ms == 0 {
            DEFAULT_NAVIGATE_TIMEOUT_MS
        } else {
            timeout_ms
                .clamp(MIN_NAVIGATE_TIMEOUT_MS, MAX_NAVIGATE_TIMEOUT_MS)
                .max(DEFAULT_NAVIGATE_TIMEOUT_MS)
        });
        let (nav, cmd_saw_crash) = self
            .send_crash_recovery_command("Page.navigate", json!({ "url": url }), nav_cmd_timeout)
            .await?;
        saw_crash |= cmd_saw_crash;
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
        let (loaded, mut ready_state) = self
            .wait_for_load_state_with_recovery(
                wait_until,
                timeout_ms,
                start_load_seq,
                start_page_load_seq,
                !loader_id.is_null(),
                saw_crash,
                start_reloaded_seq,
            )
            .await;

        let re_enable_now = loaded || !wait_until.trim().eq_ignore_ascii_case("none");
        self.finish_crash_recovery_domains(saw_crash, re_enable_now)
            .await?;
        let nav_summary = self.read_page_nav_summary().await;
        let final_url = nav_summary
            .as_ref()
            .map(|(u, _, _)| u.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| url.to_string());
        let title = nav_summary
            .as_ref()
            .map(|(_, t, _)| t.clone())
            .filter(|s| !s.is_empty());
        if ready_state.is_none() {
            ready_state = nav_summary
                .as_ref()
                .map(|(_, _, r)| r.clone())
                .filter(|s| !s.is_empty());
        }
        let timed_out = !loaded
            && !wait_until.trim().eq_ignore_ascii_case("none")
            && self.events.pending_dialog.is_none();

        let mut out = json!({
            "frameId": frame_id,
            "loaderId": loader_id,
            "final_url": final_url,
            "ready_state": ready_state,
            "loaded": loaded,
            "dialog": self.events.pending_dialog,
            "console_error_count": self.console_error_count(),
        });
        if let Some(t) = title {
            out["title"] = json!(t);
        }
        if final_url != url {
            out["redirected_from"] = json!(url);
        }
        if timed_out {
            out["timed_out"] = json!(true);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn wait_for_load_state_with_recovery(
        &mut self,
        wait_until: &str,
        timeout_ms: u64,
        start_load_seq: u64,
        start_page_load_seq: u64,
        has_loader: bool,
        recovering_from_crash: bool,
        start_reloaded_seq: u64,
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
            let crash_renderer_reloaded =
                !recovering_from_crash || self.events.reloaded_after_crash_seq > start_reloaded_seq;
            if !is_ext
                && !crash_renderer_reloaded
                && wait_started.elapsed() < Duration::from_millis(2_000)
            {
                continue;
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
        let opts = crate::browser::cdp_screenshot::BrowserScreenshotOptions {
            full_page,
            ..Default::default()
        };
        self.capture_screenshot_with_options(&opts).await
    }

    pub async fn resolve_backend_node_center(
        &mut self,
        backend_node_id: i64,
    ) -> Result<(f64, f64)> {
        self.resolve_backend_node_center_in_session(backend_node_id, None, None, (0.0, 0.0))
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
        if !Box::pin(self.is_document_hidden()).await? {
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
            if self.pending_dialog().is_some() {
                break;
            }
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
            if self.pending_dialog().is_some() {
                break;
            }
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

    pub(crate) async fn eval_js_in_session(
        &mut self,
        oopif_session_id: Option<&str>,
        expression: &str,
    ) -> Result<Value> {
        if oopif_session_id.is_none() {
            return self.eval_js(expression).await;
        }
        let res = self
            .send_scoped_command(
                oopif_session_id,
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                "JavaScript exception",
                exc,
            ));
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    pub(crate) async fn probe_and_dom_click_at_point_in_session(
        &mut self,
        oopif_session_id: Option<&str>,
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
                {DEEP_ELEMENT_FROM_POINT_JS}\
                const found = deepElementFromPoint(document, {sx}, {sy});\
                if (!found || !found.el) return {{ found: false, reason: 'no DOM element at coordinates' }};\
                const tag = (found.el.tagName || '').toUpperCase();\
                if (tag === 'IFRAME' || tag === 'FRAME') {{\
                    let accessible = false;\
                    try {{ accessible = Boolean(found.el.contentDocument); }} catch (_) {{ accessible = false; }}\
                    if (!accessible) {{\
                        return {{ found: false, cross_origin_iframe: true, reason: 'coordinate landed on cross-origin iframe' }};\
                    }}\
                }}\
                return ({DOM_CLICK_ELEMENT_JS}).call(found.el, found.x, found.y, {btn_code}, {count});\
            }})()"
        );
        self.eval_js_in_session(oopif_session_id, &expr).await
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
        let val = self
            .probe_and_dom_click_at_point_in_session(None, sx, sy, button, click_count)
            .await?;
        if val.get("found").and_then(Value::as_bool) == Some(true) {
            return Ok(val);
        }
        if val.get("cross_origin_iframe").and_then(Value::as_bool) == Some(true) {
            if let Some(oopif_val) = self
                .dispatch_dom_click_in_oopif_at_point(sx, sy, button, click_count)
                .await?
            {
                return Ok(oopif_val);
            }
        }
        let reason = val
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("target element not found");
        let recovery = if reason.contains("no DOM element at coordinates") {
            ". Call `browser.activateTab(tab_id)` first or click by `selector`/`element_index` so out-of-viewport targets scroll into view"
        } else {
            ""
        };
        Err(AutomationError::BrowserCdp(format!(
            "tab is hidden (visibilityState='hidden') and DOM click fallback at ({sx}, {sy}) failed: {reason}{recovery}"
        )))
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
        if let Some(commands) = cdp_editing_commands(chord) {
            down_params["commands"] = json!(commands);
        }
        self.send_command("Input.dispatchKeyEvent", down_params)
            .await?;
        if self.pending_dialog().is_some() {
            return Ok(());
        }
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

    async fn scroll_dom_at_point(
        &mut self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> Result<()> {
        let sx = if x.is_finite() { x } else { 0.0 };
        let sy = if y.is_finite() { y } else { 0.0 };
        let sdx = if delta_x.is_finite() { delta_x } else { 0.0 };
        let sdy = if delta_y.is_finite() { delta_y } else { 0.0 };
        let expr = format!(
            "(() => {{ {DEEP_ELEMENT_FROM_POINT_JS} {SCROLL_CHAIN_JS} return ({SCROLL_DOM_AT_POINT_JS})({sx}, {sy}, {sdx}, {sdy}); }})()"
        );
        self.eval_js(&expr).await?;
        Ok(())
    }

    async fn read_scroll_metrics_at_point(&mut self, x: f64, y: f64) -> Option<Value> {
        let sx = if x.is_finite() { x } else { 0.0 };
        let sy = if y.is_finite() { y } else { 0.0 };
        let expr = format!(
            "(() => {{ {DEEP_ELEMENT_FROM_POINT_JS} {SCROLL_CHAIN_JS} return ({READ_SCROLL_POS_AT_POINT_JS})({sx}, {sy}); }})()"
        );
        let val = self.eval_js(&expr).await.ok()?;
        val.get("scroll_pos_x").and_then(Value::as_f64)?;
        val.get("scroll_pos_y").and_then(Value::as_f64)?;
        Some(val)
    }

    pub async fn scroll(&mut self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<()> {
        let _ = self.scroll_with_feedback(x, y, delta_x, delta_y).await?;
        Ok(())
    }

    pub async fn scroll_with_feedback(
        &mut self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    ) -> Result<Value> {
        fn moved(before: &Value, after: &Value) -> bool {
            ["chain_x", "chain_y", "scroll_pos_x", "scroll_pos_y"]
                .iter()
                .any(|&key| before[key] != after[key])
        }
        let before = self.read_scroll_metrics_at_point(x, y).await;
        let mut method = "cdp_wheel";
        if self.is_extension_transport() || self.is_document_hidden().await? {
            self.scroll_dom_at_point(x, y, delta_x, delta_y).await?;
            method = "dom_fallback";
        } else {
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
            // The compositor acknowledges input before the next paint. An
            // immediate fallback applies the delta twice on a responsive tab.
            // Skip polling + DOM fallback when the scroll chain is already at
            // the boundary in the requested direction.
            if let Some(ref b) = before {
                let can_move_x = (delta_x > 0.0
                    && b.get("can_scroll_right")
                        .and_then(Value::as_bool)
                        .unwrap_or(true))
                    || (delta_x < 0.0
                        && b.get("can_scroll_left")
                            .and_then(Value::as_bool)
                            .unwrap_or(true));
                let can_move_y = (delta_y > 0.0
                    && b.get("can_scroll_down")
                        .and_then(Value::as_bool)
                        .unwrap_or(true))
                    || (delta_y < 0.0
                        && b.get("can_scroll_up")
                            .and_then(Value::as_bool)
                            .unwrap_or(true));
                if can_move_x || can_move_y {
                    const POLL_DELAYS_MS: [u64; 4] = [12, 16, 20, 24];
                    for (attempt, delay_ms) in POLL_DELAYS_MS.iter().enumerate() {
                        tokio::time::sleep(Duration::from_millis(*delay_ms)).await;
                        let Some(a) = self.read_scroll_metrics_at_point(x, y).await else {
                            break;
                        };
                        if moved(b, &a) {
                            break;
                        }
                        if attempt == POLL_DELAYS_MS.len() - 1 {
                            self.scroll_dom_at_point(x, y, delta_x, delta_y).await?;
                            method = "dom_fallback";
                        }
                    }
                }
            }
        }
        let after = self.read_scroll_metrics_at_point(x, y).await;
        let mut scrolled = json!({ "x": x, "y": y, "delta_x": delta_x, "delta_y": delta_y });
        if method != "cdp_wheel" {
            scrolled["method"] = json!(method);
        }
        if let Some(ref a) = after {
            let sx = a["scroll_pos_x"].as_f64().unwrap_or(0.0);
            let sy = a["scroll_pos_y"].as_f64().unwrap_or(0.0);
            scrolled["scroll_x"] = json!(sx);
            scrolled["scroll_y"] = json!(sy);
            if let Some(max_y) = a.get("max_scroll_y").and_then(Value::as_f64) {
                scrolled["max_scroll_y"] = json!(max_y);
            }
            if let Some(at_top) = a.get("at_top").and_then(Value::as_bool) {
                scrolled["at_top"] = json!(at_top);
            }
            if let Some(at_bottom) = a.get("at_bottom").and_then(Value::as_bool) {
                scrolled["at_bottom"] = json!(at_bottom);
            }
            if let Some(ref b) = before {
                scrolled["moved"] = json!(moved(b, a));
            }
        }
        Ok(scrolled)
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
            return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                "JavaScript exception",
                exc,
            ));
        }
        if let Some(val) = res.pointer("/result/value") {
            return Ok(val.clone());
        }
        if let Some(remote) = res.get("result") {
            let ty = remote.get("type").and_then(Value::as_str).unwrap_or("");
            if ty == "undefined" {
                return Ok(Value::Null);
            }
            if remote.get("objectId").is_some() {
                return Ok(json!({
                    "unserializable": true,
                    "type": ty,
                    "description": remote.get("description").and_then(Value::as_str).unwrap_or(ty),
                }));
            }
            return Ok(remote.clone());
        }
        Ok(Value::Null)
    }
}

pub(crate) fn is_extension_session_broken_error_msg(raw: &str) -> bool {
    let msg = raw.to_ascii_lowercase();
    msg.contains("debugger unattached")
        || msg.contains("debugger is not attached")
        || msg.contains("chrome_debugger_detached")
        || msg.contains("detached while handling command")
        || msg.contains("target closed")
        || msg.contains("not part of browser session")
        || msg.contains("is not active")
        || msg.contains("extension bridge unreachable")
        || msg.contains("extension bridge connect timeout")
        || msg.contains("extension bridge closed without response")
}

pub(crate) fn is_domain_not_enabled_error(err: &AutomationError) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    (msg.contains("not enabled") || msg.contains("not been enabled"))
        && (msg.contains("agent") || msg.contains("domain"))
}

pub(crate) fn is_extension_session_broken_error(err: &AutomationError) -> bool {
    is_extension_session_broken_error_msg(&err.to_string())
}

fn record_if_event(
    events: &mut CdpEventStore,
    attached_session_id: Option<&str>,
    attached_target_id: Option<&str>,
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
    if method == "Target.targetCrashed" {
        if let (Some(our_tid), Some(ev_tid)) = (
            attached_target_id,
            params.get("targetId").and_then(Value::as_str),
        ) {
            if our_tid != ev_tid {
                return false;
            }
        }
    }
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
#[path = "cdp_tests.rs"]
mod tests;
