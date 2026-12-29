use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_EVENT_BUFFER: usize = 200;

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
    pub parent_target_id: Option<String>,
    pub offset_x: f64,
    pub offset_y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Default)]
pub(crate) struct CdpEventStore {
    pub(crate) console_messages: VecDeque<ConsoleEvent>,
    pub(crate) pending_dialog: Option<DialogEvent>,
    pub(crate) downloads: VecDeque<DownloadEvent>,
    pub(crate) network_responses: VecDeque<NetworkResponseEvent>,
    pub(crate) network_inflight: HashMap<String, Instant>,
    pub(crate) last_network_activity: Option<Instant>,
    pub(crate) network_finished: VecDeque<String>,
    pub(crate) network_failed: VecDeque<(String, String)>,
    pub(crate) load_event_seq: u64,
    pub(crate) page_load_seq: u64,
    pub(crate) target_crashed: bool,
    pub(crate) target_closed: bool,
    pub(crate) target_crash_reason: Option<String>,
    pub(crate) reloaded_after_crash_seq: u64,
    pub(crate) network_tx: Option<tokio::sync::broadcast::Sender<NetworkResponseEvent>>,
}

impl CdpEventStore {
    pub(crate) fn clear_target_crashed(&mut self) {
        self.target_crashed = false;
        self.target_crash_reason = None;
    }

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
            "Network.requestWillBeSent" => {
                let resource_type = params.get("type").and_then(Value::as_str).unwrap_or("");
                if !matches!(resource_type, "WebSocket" | "EventSource") {
                    if let Some(request_id) = params
                        .get("requestId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.mark_network_request_started(request_id.to_string());
                    }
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
                    self.mark_network_request_settled(request_id);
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
                    self.mark_network_request_settled(request_id);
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
            "Inspector.targetCrashed" | "Target.targetCrashed" => {
                self.target_crashed = true;
                let status = params
                    .get("status")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let code = params.get("errorCode").and_then(Value::as_i64);
                let reason = match (status, code) {
                    (Some(st), Some(c)) => format!("target crashed ({st}, code={c})"),
                    (Some(st), None) => format!("target crashed ({st})"),
                    (None, Some(c)) => format!("target crashed (code={c})"),
                    (None, None) => "target crashed".to_string(),
                };
                self.target_crash_reason = Some(reason);
            }
            "Inspector.targetReloadedAfterCrash" => {
                self.target_crashed = false;
                self.target_crash_reason = None;
                self.reloaded_after_crash_seq = self.reloaded_after_crash_seq.saturating_add(1);
            }
            "Inspector.detached" => {
                let reason = params
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let lower = reason.to_ascii_lowercase();
                if lower.contains("crash") || lower.contains("target_closed") {
                    self.target_crashed = true;
                    if lower.contains("target_closed") {
                        self.target_closed = true;
                    }
                    self.target_crash_reason = Some(format!("target crashed ({reason})"));
                }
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

    pub(crate) fn set_network_broadcaster(
        &mut self,
        tx: tokio::sync::broadcast::Sender<NetworkResponseEvent>,
    ) {
        self.network_tx = Some(tx);
    }

    fn push_network_response(&mut self, event: NetworkResponseEvent) {
        if let Some(ref tx) = self.network_tx {
            let _ = tx.send(event.clone());
        }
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

    fn mark_network_request_started(&mut self, request_id: String) {
        let now = Instant::now();
        self.last_network_activity = Some(now);
        if !self.network_inflight.contains_key(&request_id)
            && self.network_inflight.len() >= MAX_EVENT_BUFFER * 2
        {
            if let Some(oldest_key) = self
                .network_inflight
                .iter()
                .min_by_key(|(_, started)| *started)
                .map(|(k, _)| k.clone())
            {
                self.network_inflight.remove(&oldest_key);
            }
        }
        self.network_inflight.insert(request_id, now);
    }

    fn mark_network_request_settled(&mut self, request_id: &str) {
        self.network_inflight.remove(request_id);
        self.last_network_activity = Some(Instant::now());
    }

    pub(crate) fn in_flight_request_count(&self) -> usize {
        self.network_inflight.len()
    }

    pub(crate) fn last_network_activity(&self) -> Option<Instant> {
        self.last_network_activity
    }

    pub(crate) fn prune_stale_inflight(&mut self, max_age: Duration) {
        let now = Instant::now();
        self.network_inflight
            .retain(|_, started| now.saturating_duration_since(*started) < max_age);
    }

    pub(crate) fn clear_network_inflight(&mut self) {
        self.network_inflight.clear();
        self.last_network_activity = None;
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
