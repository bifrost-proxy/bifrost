use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;
use ring::digest;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, oneshot};

#[path = "devtools_network.rs"]
mod devtools_network;
use devtools_network::{merge_network_event, merge_network_events, network_event_from_input};

const BRIDGE_COMMAND_QUEUE_CAPACITY: usize = 128;
const SESSION_LIVE_QUEUE_CAPACITY: usize = 512;
const BRIDGE_SEEN_SEQ_CAPACITY: usize = 2048;
const PAGE_CONSOLE_CACHE_CAPACITY: usize = 500;
const PAGE_NETWORK_CACHE_CAPACITY: usize = 500;
const GLOBAL_EVENT_CHANNEL_CAPACITY: usize = 256;
const DEFAULT_EVAL_TIMEOUT_MS: u64 = 5_000;
const MAX_EVAL_TIMEOUT_MS: u64 = 60_000;
const DEFAULT_REFRESH_WAIT_MS: u64 = 3_000;
const MAX_REFRESH_WAIT_MS: u64 = 30_000;
const MIGRATED_PAGE_TTL_MS: u64 = 10 * 60 * 1_000;
const IDLE_SESSION_TTL_MS: u64 = 30 * 60 * 1_000;
const DISCONNECTED_PAGE_TTL_MS: u64 = 10 * 60 * 1_000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DebugAdapterKind {
    PageBridge,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DebugFidelity {
    Fallback,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DebugPageState {
    Candidate,
    Discoverable,
    FallbackAttached,
    Stale,
    Denied,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DevtoolsMode {
    Read,
    Control,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatchedDevtoolsRule {
    pub pattern: String,
    pub raw: Option<String>,
    pub line: Option<usize>,
    #[serde(default)]
    pub evaluate_allowlist: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CapabilityMatrix {
    pub console_subscribe: String,
    pub dom_snapshot: String,
    pub runtime_evaluate: String,
    pub network_observe: String,
    pub debugger_breakpoints: String,
    pub page_screenshot: String,
    pub input_dispatch: String,
}

impl CapabilityMatrix {
    fn page_bridge(mode: &DevtoolsMode) -> Self {
        Self {
            console_subscribe: "supported".to_string(),
            dom_snapshot: "supported".to_string(),
            runtime_evaluate: match mode {
                DevtoolsMode::Control => "supported".to_string(),
                DevtoolsMode::Read => "read_only".to_string(),
            },
            network_observe: "partial".to_string(),
            debugger_breakpoints: "unsupported".to_string(),
            page_screenshot: "unsupported".to_string(),
            input_dispatch: "unsupported".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DevtoolsCaptureWindow {
    pub recording_since_ms: u64,
    pub dom_version: u64,
    pub console_buffer_capacity: usize,
    pub console_evicted_count: u64,
    pub network_buffer_capacity: usize,
    pub network_evicted_count: u64,
    pub bridge_transport: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugPage {
    pub page_id: String,
    pub title: Option<String>,
    pub url: String,
    pub origin: String,
    pub user_agent: Option<String>,
    pub adapter: DebugAdapterKind,
    pub fidelity: DebugFidelity,
    pub state: DebugPageState,
    pub mode: DevtoolsMode,
    pub matched_rule: Option<MatchedDevtoolsRule>,
    pub traffic_ids: Vec<String>,
    pub last_seen_at_ms: u64,
    pub capabilities: CapabilityMatrix,
    pub status_reason: Option<String>,
    #[serde(skip_serializing)]
    pub bridge_token: String,
    #[serde(rename = "tab_id", default, skip_serializing_if = "Option::is_none")]
    pub bridge_tab_id: Option<String>,
    #[serde(skip_serializing)]
    pub dom_snapshot: Option<String>,
    #[serde(skip_serializing)]
    pub dom_tree: Option<serde_json::Value>,
    #[serde(skip_serializing)]
    pub dom_updated_at_ms: u64,
    #[serde(skip_serializing)]
    pub console_messages: Vec<ConsoleMessage>,
    #[serde(skip_serializing)]
    pub network_events: Vec<NetworkEvent>,
    #[serde(skip_serializing)]
    pub storage_snapshot: Option<StorageSnapshot>,
    #[serde(default)]
    pub evaluate_allowlist: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_metrics: Option<serde_json::Value>,
    #[serde(default)]
    pub dom_version: u64,
    #[serde(default)]
    pub recording_since_ms: u64,
    #[serde(skip_serializing)]
    pub console_evicted_count: u64,
    #[serde(skip_serializing)]
    pub network_evicted_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_transport: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleMessage {
    pub level: String,
    pub text: String,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct NetworkEvent {
    pub url: String,
    pub method: String,
    pub status: Option<u16>,
    pub resource_type: String,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query_params: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub response_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_cache: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_req_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_req_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub traffic_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StorageSnapshot {
    pub local_storage: Vec<(String, String)>,
    pub session_storage: Vec<(String, String)>,
    pub cookies: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugSession {
    pub session_id: String,
    pub page_id: String,
    pub adapter: DebugAdapterKind,
    pub mode: DevtoolsMode,
    pub state: String,
    pub opened_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdpTargetInfo {
    pub id: String,
    #[serde(rename = "type")]
    pub target_type: String,
    pub title: String,
    pub url: String,
    pub web_socket_debugger_url: String,
}

#[derive(Debug, Clone)]
pub struct RegisterPageInput {
    pub url: String,
    pub origin: String,
    pub traffic_id: String,
    pub mode: DevtoolsMode,
    pub matched_rule: Option<MatchedDevtoolsRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluateAuditRecord {
    pub ts_unix_ms: u64,
    pub rule_id: Option<String>,
    pub target_url: String,
    pub target_page_id: String,
    pub caller_client_id: Option<String>,
    pub expression_sha256: String,
    pub expression_preview: String,
    pub world: String,
    pub rejected_by_allowlist: bool,
}

#[derive(Default, Debug, Deserialize)]
pub struct BridgeHelloPayload {
    pub token: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    pub tab_id: Option<String>,
    pub title: Option<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub dom_snapshot: Option<String>,
    #[serde(default)]
    pub dom_tree: Option<serde_json::Value>,
    #[serde(default)]
    pub storage: Option<StorageSnapshot>,
    #[serde(default)]
    pub console: Vec<ConsoleMessage>,
    #[serde(default)]
    pub network: Vec<NetworkEventInput>,
    #[serde(default)]
    pub dom_version: Option<u64>,
    #[serde(default)]
    pub device_metrics: Option<serde_json::Value>,
    #[serde(default)]
    pub transport: Option<String>,
}

#[derive(Default, Debug, Deserialize)]
pub struct BridgeConsolePayload {
    pub token: String,
    pub level: Option<String>,
    pub text: String,
    #[serde(default)]
    pub at_ms: Option<u64>,
    #[serde(default)]
    pub args: Vec<serde_json::Value>,
    #[serde(default)]
    pub raw: Option<String>,
    #[serde(default)]
    pub msg_id: Option<u64>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub stack: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BridgeClosePayload {
    pub token: String,
}

#[derive(Default, Debug, Clone, Deserialize)]
pub struct NetworkEventInput {
    pub url: String,
    pub method: Option<String>,
    pub status: Option<u16>,
    #[serde(rename = "type")]
    pub resource_type: Option<String>,
    #[serde(default)]
    pub client_req_id: Option<String>,
    #[serde(default)]
    pub query_params: Vec<(String, String)>,
    #[serde(default)]
    pub request_headers: Vec<(String, String)>,
    #[serde(default)]
    pub response_headers: Vec<(String, String)>,
    #[serde(default)]
    pub from_cache: Option<bool>,
    #[serde(default)]
    pub local_req_id: Option<String>,
    #[serde(default)]
    pub at_ms: Option<u64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub error_text: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct BridgeNetworkPayload {
    pub token: String,
    pub event: NetworkEventInput,
}

#[derive(Debug, Deserialize)]
pub struct BridgeNodeSelectedPayload {
    pub token: String,
    pub node_id: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct BridgeEvalCommand {
    pub eval_id: u64,
    pub expression: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_result_chars: Option<usize>,
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeDomQueryCommand {
    pub eval_id: u64,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_rect: bool,
    #[serde(default = "default_true_bool")]
    pub include_attrs: bool,
    #[serde(default)]
    pub outer_html: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub props: Vec<String>,
    #[serde(default)]
    pub all_styles: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeOverlayCommand {
    HighlightNode { node_id: u64 },
    StartInspect,
    HideHighlight,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeServerMessage {
    Eval {
        command: BridgeEvalCommand,
    },
    DomQuery {
        command: BridgeDomQueryCommand,
    },
    Overlay {
        command: BridgeOverlayCommand,
    },
    SnapshotRequest {
        scope: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum DevtoolsGlobalEvent {
    PageOnline {
        page: Box<DebugPage>,
    },
    Console {
        page_id: String,
        tab_id: Option<String>,
        url: String,
        origin: String,
        message: ConsoleMessage,
    },
    Network {
        page_id: String,
        tab_id: Option<String>,
        url: String,
        origin: String,
        event: NetworkEvent,
    },
    NodeSelected {
        page_id: String,
        tab_id: Option<String>,
        node_id: u64,
    },
    Disconnected {
        page_id: String,
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageSummaryCounts {
    pub console_count: usize,
    pub console_error_count: usize,
    pub console_warn_count: usize,
    pub network_count: usize,
    pub network_error_count: usize,
    pub has_dom: bool,
    pub dom_updated_at_ms: u64,
    pub cookies_count: usize,
    pub local_storage_count: usize,
    pub session_storage_count: usize,
    pub bridge_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevtoolsStatusSummary {
    pub online_pages: usize,
    pub attached_pages: usize,
    pub candidate_pages: usize,
    pub stale_pages: usize,
    pub denied_pages: usize,
    pub connected_bridges: usize,
    pub active_sessions: usize,
    pub evaluate_audit_count: usize,
    pub evaluate_audit_capacity: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DevtoolsLiveMessage {
    Snapshot { snapshot: serde_json::Value },
    Console { message: ConsoleMessage },
    Network { event: NetworkEvent },
    NodeSelected { node_id: u64 },
    Disconnected { page_id: String, reason: String },
}

#[derive(Debug, Deserialize)]
pub struct BridgeEvalPollPayload {
    pub token: String,
}

#[derive(Debug, Deserialize)]
pub struct BridgeEvalResultPayload {
    pub token: String,
    pub eval_id: u64,
    pub result: Option<serde_json::Value>,
    pub exception: Option<String>,
}

type PendingSnapshotRequest = (Option<String>, Option<String>);

pub struct BrowserDebugBroker {
    pages: RwLock<HashMap<String, DebugPage>>,
    sessions: RwLock<HashMap<String, DebugSession>>,
    eval_next_id: AtomicU64,
    eval_pending: RwLock<HashMap<String, Vec<BridgeEvalCommand>>>,
    eval_results: RwLock<HashMap<u64, Result<serde_json::Value, String>>>,
    eval_waiters: RwLock<HashMap<u64, oneshot::Sender<Result<serde_json::Value, String>>>>,
    snapshot_waiters: RwLock<HashMap<String, oneshot::Sender<serde_json::Value>>>,
    migrated_pages: RwLock<HashMap<String, (String, u64)>>,
    dom_query_pending: RwLock<HashMap<String, Vec<BridgeDomQueryCommand>>>,
    snapshot_pending: RwLock<HashMap<String, Vec<PendingSnapshotRequest>>>,
    overlay_pending: RwLock<HashMap<String, Vec<BridgeOverlayCommand>>>,
    bridge_senders: RwLock<HashMap<String, mpsc::Sender<BridgeServerMessage>>>,
    session_senders: RwLock<HashMap<String, mpsc::Sender<DevtoolsLiveMessage>>>,
    bridge_seen_seqs: RwLock<HashMap<String, VecDeque<u64>>>,
    evaluate_audit: RwLock<VecDeque<EvaluateAuditRecord>>,
    evaluate_audit_capacity: usize,
    global_events: broadcast::Sender<DevtoolsGlobalEvent>,
}

pub type SharedBrowserDebugBroker = Arc<BrowserDebugBroker>;

impl BrowserDebugBroker {
    pub fn new() -> Self {
        let (global_events, _) = broadcast::channel(GLOBAL_EVENT_CHANNEL_CAPACITY);
        Self {
            pages: RwLock::new(HashMap::new()),
            sessions: RwLock::new(HashMap::new()),
            eval_next_id: AtomicU64::new(0),
            eval_pending: RwLock::new(HashMap::new()),
            eval_results: RwLock::new(HashMap::new()),
            eval_waiters: RwLock::new(HashMap::new()),
            snapshot_waiters: RwLock::new(HashMap::new()),
            migrated_pages: RwLock::new(HashMap::new()),
            dom_query_pending: RwLock::new(HashMap::new()),
            snapshot_pending: RwLock::new(HashMap::new()),
            overlay_pending: RwLock::new(HashMap::new()),
            bridge_senders: RwLock::new(HashMap::new()),
            session_senders: RwLock::new(HashMap::new()),
            bridge_seen_seqs: RwLock::new(HashMap::new()),
            evaluate_audit: RwLock::new(VecDeque::new()),
            evaluate_audit_capacity: std::env::var("BIFROST_DEVTOOLS_EVALUATE_AUDIT_CAPACITY")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|value| *value > 0)
                .unwrap_or(1000),
            global_events,
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<DevtoolsGlobalEvent> {
        self.global_events.subscribe()
    }

    pub fn event_subscriber_count(&self) -> usize {
        self.global_events.receiver_count()
    }

    pub fn register_page_candidate(&self, input: RegisterPageInput) -> (String, String) {
        let page_id = format!("pg_{}", uuid::Uuid::new_v4().simple());
        let bridge_token = format!("bdt_{}", uuid::Uuid::new_v4().simple());
        let capabilities = CapabilityMatrix::page_bridge(&input.mode);
        let evaluate_allowlist = input
            .matched_rule
            .as_ref()
            .map(|rule| rule.evaluate_allowlist.clone())
            .unwrap_or_default();
        let page = DebugPage {
            page_id: page_id.clone(),
            title: None,
            url: input.url,
            origin: input.origin,
            user_agent: None,
            adapter: DebugAdapterKind::PageBridge,
            fidelity: DebugFidelity::Fallback,
            state: DebugPageState::Candidate,
            mode: input.mode,
            matched_rule: input.matched_rule,
            traffic_ids: vec![input.traffic_id],
            last_seen_at_ms: now_ms(),
            capabilities,
            status_reason: None,
            bridge_token: bridge_token.clone(),
            bridge_tab_id: None,
            dom_snapshot: None,
            dom_tree: None,
            dom_updated_at_ms: 0,
            console_messages: Vec::new(),
            network_events: Vec::new(),
            storage_snapshot: None,
            evaluate_allowlist,
            device_metrics: None,
            dom_version: 0,
            recording_since_ms: now_ms(),
            console_evicted_count: 0,
            network_evicted_count: 0,
            bridge_transport: None,
        };
        self.pages.write().insert(page_id.clone(), page);
        (page_id, bridge_token)
    }

    pub fn bridge_hello(&self, page_id: &str, payload: BridgeHelloPayload) -> Result<(), String> {
        let connected_page_ids: HashSet<String> =
            self.bridge_senders.read().keys().cloned().collect();
        let mut pages = self.pages.write();
        let expected_token = pages
            .get(page_id)
            .map(|page| page.bridge_token.clone())
            .ok_or_else(|| "page not found".to_string())?;
        if expected_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        let mut tab_id = payload
            .tab_id
            .clone()
            .filter(|value| !value.trim().is_empty());
        if let Some(original_tab_id) = tab_id.clone() {
            let same_tab_online = pages.iter().any(|(id, existing)| {
                id != page_id
                    && connected_page_ids.contains(id)
                    && existing.bridge_tab_id.as_deref() == Some(original_tab_id.as_str())
                    && matches!(existing.adapter, DebugAdapterKind::PageBridge)
            });
            if same_tab_online {
                tab_id = Some(format!("{original_tab_id}:{page_id}"));
            }
        }
        let replaced_page_ids: Vec<String> = tab_id
            .as_ref()
            .map(|tab_id| {
                pages
                    .iter()
                    .filter_map(|(id, existing)| {
                        if id != page_id
                            && !connected_page_ids.contains(id)
                            && existing.bridge_tab_id.as_deref() == Some(tab_id.as_str())
                            && matches!(existing.adapter, DebugAdapterKind::PageBridge)
                        {
                            Some(id.clone())
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(tab_id) = &tab_id {
            pages.retain(|id, existing| {
                id == page_id
                    || connected_page_ids.contains(id)
                    || existing.bridge_tab_id.as_deref() != Some(tab_id.as_str())
                    || !matches!(existing.adapter, DebugAdapterKind::PageBridge)
            });
        }
        drop(pages);
        for replaced_page_id in replaced_page_ids {
            self.migrate_page_references(&replaced_page_id, page_id);
        }
        let mut pages = self.pages.write();
        let page = pages
            .get_mut(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        page.bridge_tab_id = tab_id;
        if let Some(title) = payload.title.clone() {
            if !title.trim().is_empty() {
                page.title = Some(title);
            }
        }
        if let Some(url) = payload.url.clone() {
            page.url = url;
        }
        if payload.user_agent.is_some() {
            page.user_agent = payload.user_agent.clone();
        }
        page.state = DebugPageState::Discoverable;
        page.last_seen_at_ms = now_ms();
        if let Some(device_metrics) = payload.device_metrics.clone() {
            page.device_metrics = Some(device_metrics);
        }
        if let Some(transport) = payload.transport.clone() {
            if !transport.trim().is_empty() {
                page.bridge_transport = Some(transport);
            }
        }
        if let Some(ver) = payload.dom_version {
            if ver > page.dom_version {
                page.dom_version = ver;
            }
        }
        if payload.dom_snapshot.is_some() || payload.dom_tree.is_some() {
            if payload.dom_snapshot.is_some() {
                page.dom_snapshot = payload.dom_snapshot.clone();
            }
            if payload.dom_tree.is_some() {
                page.dom_tree = payload.dom_tree.clone();
            }
            page.dom_updated_at_ms = now_ms();
            if payload.dom_version.is_none() {
                page.dom_version = page.dom_version.saturating_add(1);
            }
        }
        if let Some(storage) = payload.storage.clone() {
            page.storage_snapshot = Some(storage);
        }
        if !payload.console.is_empty() {
            for msg in &payload.console {
                push_console_message_deduped(page, msg.clone());
            }
        }
        if !payload.network.is_empty() {
            let events: Vec<NetworkEvent> = payload
                .network
                .iter()
                .cloned()
                .filter_map(network_event_from_input)
                .collect();
            merge_network_events(&mut page.network_events, events);
            let evicted = trim_vec_front(&mut page.network_events, PAGE_NETWORK_CACHE_CAPACITY);
            page.network_evicted_count = page.network_evicted_count.saturating_add(evicted as u64);
        }
        let request_id = payload.request_id.clone();
        let page_clone = page.clone();
        let full_scoped = scoped_snapshot_for_page(page, payload.scope.as_deref());
        let snapshot = snapshot_from_bridge_payload(page, payload);
        drop(pages);
        if let Some(req_id) = request_id {
            if let Some(waiter) = self.snapshot_waiters.write().remove(&req_id) {
                let _ = waiter.send(full_scoped);
            }
        }
        let _ = self.global_events.send(DevtoolsGlobalEvent::PageOnline {
            page: Box::new(page_clone),
        });
        self.push_live_to_page(page_id, DevtoolsLiveMessage::Snapshot { snapshot });
        Ok(())
    }

    pub fn bridge_console(
        &self,
        page_id: &str,
        payload: BridgeConsolePayload,
    ) -> Result<(), String> {
        let mut pages = self.pages.write();
        let page = pages
            .get_mut(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        if page.bridge_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        let message = ConsoleMessage {
            level: payload.level.unwrap_or_else(|| "log".to_string()),
            text: payload.text,
            at_ms: payload.at_ms.unwrap_or_else(now_ms),
            args: payload.args,
            raw: payload.raw,
            msg_id: payload.msg_id,
            source: payload.source,
            stack: payload.stack,
        };
        page.last_seen_at_ms = now_ms();
        if !push_console_message_deduped(page, message.clone()) {
            return Ok(());
        }
        let tab_id = page.bridge_tab_id.clone();
        let url = page.url.clone();
        let origin = page.origin.clone();
        drop(pages);
        let _ = self.global_events.send(DevtoolsGlobalEvent::Console {
            page_id: page_id.to_string(),
            tab_id,
            url,
            origin,
            message: message.clone(),
        });
        self.push_live_to_page(page_id, DevtoolsLiveMessage::Console { message });
        Ok(())
    }

    pub fn bridge_close(&self, page_id: &str, payload: BridgeClosePayload) -> Result<(), String> {
        let mut pages = self.pages.write();
        let page = pages
            .get_mut(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        if page.bridge_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        page.state = DebugPageState::Stale;
        page.status_reason =
            Some("page bridge disconnected; waiting for reload reconnect".to_string());
        page.last_seen_at_ms = now_ms();
        let reason = page
            .status_reason
            .clone()
            .unwrap_or_else(|| "page bridge disconnected".to_string());
        drop(pages);
        let _ = self.global_events.send(DevtoolsGlobalEvent::Disconnected {
            page_id: page_id.to_string(),
            reason: reason.clone(),
        });
        self.push_live_to_page(
            page_id,
            DevtoolsLiveMessage::Disconnected {
                page_id: page_id.to_string(),
                reason,
            },
        );
        Ok(())
    }

    pub fn queue_eval(&self, page_id: &str, expression: String) -> Result<u64, String> {
        self.queue_eval_with_limit(page_id, expression, None)
    }

    pub fn queue_eval_with_limit(
        &self,
        page_id: &str,
        expression: String,
        max_result_chars: Option<usize>,
    ) -> Result<u64, String> {
        if !self.pages.read().contains_key(page_id) {
            return Err("page not found".to_string());
        }
        let eval_id = self.eval_next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.eval_pending
            .write()
            .entry(page_id.to_string())
            .or_default()
            .push(BridgeEvalCommand {
                eval_id,
                expression,
                max_result_chars,
            });
        self.send_eval_if_connected(page_id);
        Ok(eval_id)
    }

    fn queue_eval_with_waiter(
        &self,
        page_id: &str,
        expression: String,
        max_result_chars: Option<usize>,
    ) -> Result<(u64, oneshot::Receiver<Result<serde_json::Value, String>>), String> {
        if !self.pages.read().contains_key(page_id) {
            return Err("page not found".to_string());
        }
        let eval_id = self.eval_next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = oneshot::channel();
        self.eval_waiters.write().insert(eval_id, tx);
        self.eval_pending
            .write()
            .entry(page_id.to_string())
            .or_default()
            .push(BridgeEvalCommand {
                eval_id,
                expression,
                max_result_chars,
            });
        self.send_eval_if_connected(page_id);
        Ok((eval_id, rx))
    }

    fn send_dom_query_with_waiter(
        &self,
        page_id: &str,
        mut command: BridgeDomQueryCommand,
    ) -> Result<(u64, oneshot::Receiver<Result<serde_json::Value, String>>), String> {
        let is_http_poll = {
            let pages = self.pages.read();
            let Some(page) = pages.get(page_id) else {
                return Err("page not found".to_string());
            };
            page.bridge_transport.as_deref() == Some("http_poll")
        };
        let eval_id = self.eval_next_id.fetch_add(1, Ordering::Relaxed) + 1;
        command.eval_id = eval_id;
        let (tx, rx) = oneshot::channel();
        self.eval_waiters.write().insert(eval_id, tx);
        if let Some(sender) = self.bridge_senders.read().get(page_id).cloned() {
            if sender
                .try_send(BridgeServerMessage::DomQuery {
                    command: command.clone(),
                })
                .is_ok()
            {
                return Ok((eval_id, rx));
            }
            self.bridge_senders.write().remove(page_id);
        }
        if is_http_poll {
            self.dom_query_pending
                .write()
                .entry(page_id.to_string())
                .or_default()
                .push(command);
            return Ok((eval_id, rx));
        }
        self.eval_waiters.write().remove(&eval_id);
        Err("page bridge websocket is not connected".to_string())
    }

    async fn await_eval_waiter(
        &self,
        eval_id: u64,
        rx: oneshot::Receiver<Result<serde_json::Value, String>>,
        timeout_ms: u64,
        timeout_error: &str,
    ) -> Result<Result<serde_json::Value, String>, String> {
        let timeout = Duration::from_millis(timeout_ms.clamp(100, MAX_EVAL_TIMEOUT_MS));
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(_)) => {
                if let Some(result) = self.take_eval_result(eval_id) {
                    Ok(result)
                } else {
                    Err(timeout_error.to_string())
                }
            }
            Err(_) => {
                self.eval_waiters.write().remove(&eval_id);
                if let Some(result) = self.take_eval_result(eval_id) {
                    Ok(result)
                } else {
                    Err(timeout_error.to_string())
                }
            }
        }
    }

    pub fn bridge_eval_next(
        &self,
        page_id: &str,
        payload: BridgeEvalPollPayload,
    ) -> Result<Option<BridgeEvalCommand>, String> {
        let pages = self.pages.read();
        let page = pages
            .get(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        if page.bridge_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        drop(pages);
        let mut pending = self.eval_pending.write();
        let Some(commands) = pending.get_mut(page_id) else {
            return Ok(None);
        };
        if commands.is_empty() {
            Ok(None)
        } else {
            Ok(Some(commands.remove(0)))
        }
    }

    pub fn bridge_eval_result(
        &self,
        page_id: &str,
        payload: BridgeEvalResultPayload,
    ) -> Result<(), String> {
        let pages = self.pages.read();
        let page = pages
            .get(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        if page.bridge_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        drop(pages);
        let result = match payload.exception {
            Some(exception) => Err(exception),
            None => Ok(payload.result.unwrap_or_else(
                || serde_json::json!({"type": "undefined", "description": "undefined"}),
            )),
        };
        if let Some(waiter) = self.eval_waiters.write().remove(&payload.eval_id) {
            let _ = waiter.send(result);
        } else {
            self.eval_results.write().insert(payload.eval_id, result);
        }
        Ok(())
    }

    pub fn bridge_poll_commands(
        &self,
        page_id: &str,
        payload: BridgeEvalPollPayload,
    ) -> Result<serde_json::Value, String> {
        {
            let mut pages = self.pages.write();
            let page = pages
                .get_mut(page_id)
                .ok_or_else(|| "page not found".to_string())?;
            if page.bridge_token != payload.token {
                return Err("bridge token mismatch".to_string());
            }
            page.last_seen_at_ms = now_ms();
            if page.state == DebugPageState::Candidate || page.state == DebugPageState::Stale {
                page.state = DebugPageState::Discoverable;
            }
            if !self.bridge_senders.read().contains_key(page_id) {
                page.bridge_transport = Some("http_poll".to_string());
            }
        }
        let evals = self
            .eval_pending
            .write()
            .remove(page_id)
            .unwrap_or_default();
        let dom_queries = self
            .dom_query_pending
            .write()
            .remove(page_id)
            .unwrap_or_default();
        let overlays = self
            .overlay_pending
            .write()
            .remove(page_id)
            .unwrap_or_default();
        let snapshot_requests: Vec<serde_json::Value> = self
            .snapshot_pending
            .write()
            .remove(page_id)
            .unwrap_or_default()
            .into_iter()
            .map(|(scope, request_id)| {
                serde_json::json!({ "scope": scope, "request_id": request_id })
            })
            .collect();
        Ok(serde_json::json!({
            "evals": evals,
            "dom_queries": dom_queries,
            "overlays": overlays,
            "snapshot_requests": snapshot_requests,
        }))
    }

    pub fn bridge_ws_attach(
        &self,
        page_id: &str,
        token: &str,
        sender: mpsc::Sender<BridgeServerMessage>,
    ) -> Result<(), String> {
        {
            let mut pages = self.pages.write();
            let page = pages
                .get_mut(page_id)
                .ok_or_else(|| "page not found".to_string())?;
            if page.bridge_token != token {
                return Err("bridge token mismatch".to_string());
            }
            page.bridge_transport = Some("websocket".to_string());
            page.last_seen_at_ms = now_ms();
        }
        self.bridge_senders
            .write()
            .insert(page_id.to_string(), sender);
        self.send_eval_if_connected(page_id);
        self.send_dom_query_if_connected(page_id);
        self.send_overlay_if_connected(page_id);
        self.send_snapshot_if_connected(page_id);
        Ok(())
    }

    pub fn remember_bridge_seq(&self, page_id: &str, seq: u64) -> bool {
        let mut seen_by_page = self.bridge_seen_seqs.write();
        let seen = seen_by_page.entry(page_id.to_string()).or_default();
        if seen.contains(&seq) {
            return false;
        }
        seen.push_back(seq);
        while seen.len() > BRIDGE_SEEN_SEQ_CAPACITY {
            seen.pop_front();
        }
        true
    }

    pub fn bridge_ws_detach(&self, page_id: &str) {
        self.bridge_senders.write().remove(page_id);
        let reason = "page bridge websocket disconnected".to_string();
        let _ = self.global_events.send(DevtoolsGlobalEvent::Disconnected {
            page_id: page_id.to_string(),
            reason: reason.clone(),
        });
        self.push_live_to_page(
            page_id,
            DevtoolsLiveMessage::Disconnected {
                page_id: page_id.to_string(),
                reason,
            },
        );
    }

    pub fn session_ws_attach(
        &self,
        session_id: &str,
        sender: mpsc::Sender<DevtoolsLiveMessage>,
    ) -> Result<(), String> {
        let snapshot = self.snapshot(session_id)?;
        self.session_senders
            .write()
            .insert(session_id.to_string(), sender.clone());
        let _ = sender.try_send(DevtoolsLiveMessage::Snapshot { snapshot });
        Ok(())
    }

    pub fn session_ws_detach(&self, session_id: &str) {
        self.session_senders.write().remove(session_id);
    }

    pub fn queue_overlay(
        &self,
        page_id: &str,
        command: BridgeOverlayCommand,
    ) -> Result<(), String> {
        if !self.pages.read().contains_key(page_id) {
            return Err("page not found".to_string());
        }
        self.overlay_pending
            .write()
            .entry(page_id.to_string())
            .or_default()
            .push(command);
        self.send_overlay_if_connected(page_id);
        Ok(())
    }

    pub fn bridge_overlay_next(
        &self,
        page_id: &str,
        payload: BridgeEvalPollPayload,
    ) -> Result<Option<BridgeOverlayCommand>, String> {
        let pages = self.pages.read();
        let page = pages
            .get(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        if page.bridge_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        drop(pages);
        let mut pending = self.overlay_pending.write();
        let Some(commands) = pending.get_mut(page_id) else {
            return Ok(None);
        };
        if commands.is_empty() {
            Ok(None)
        } else {
            Ok(Some(commands.remove(0)))
        }
    }

    pub fn take_eval_result(&self, eval_id: u64) -> Option<Result<serde_json::Value, String>> {
        self.eval_results.write().remove(&eval_id)
    }

    fn send_eval_if_connected(&self, page_id: &str) {
        let Some(sender) = self.bridge_senders.read().get(page_id).cloned() else {
            return;
        };
        let commands = self
            .eval_pending
            .write()
            .remove(page_id)
            .unwrap_or_default();
        let mut iter = commands.into_iter();
        while let Some(command) = iter.next() {
            if sender
                .try_send(BridgeServerMessage::Eval {
                    command: command.clone(),
                })
                .is_err()
            {
                self.bridge_senders.write().remove(page_id);
                let mut rest = vec![command];
                rest.extend(iter);
                self.eval_pending
                    .write()
                    .entry(page_id.to_string())
                    .or_default()
                    .splice(0..0, rest);
                break;
            }
        }
    }

    fn send_dom_query_if_connected(&self, page_id: &str) {
        let Some(sender) = self.bridge_senders.read().get(page_id).cloned() else {
            return;
        };
        let commands = self
            .dom_query_pending
            .write()
            .remove(page_id)
            .unwrap_or_default();
        let mut iter = commands.into_iter();
        while let Some(command) = iter.next() {
            if sender
                .try_send(BridgeServerMessage::DomQuery {
                    command: command.clone(),
                })
                .is_err()
            {
                self.bridge_senders.write().remove(page_id);
                let mut rest = vec![command];
                rest.extend(iter);
                self.dom_query_pending
                    .write()
                    .entry(page_id.to_string())
                    .or_default()
                    .splice(0..0, rest);
                break;
            }
        }
    }

    fn send_overlay_if_connected(&self, page_id: &str) {
        let Some(sender) = self.bridge_senders.read().get(page_id).cloned() else {
            return;
        };
        let commands = self
            .overlay_pending
            .write()
            .remove(page_id)
            .unwrap_or_default();
        let mut iter = commands.into_iter();
        while let Some(command) = iter.next() {
            if sender
                .try_send(BridgeServerMessage::Overlay {
                    command: command.clone(),
                })
                .is_err()
            {
                self.bridge_senders.write().remove(page_id);
                let mut rest = vec![command];
                rest.extend(iter);
                self.overlay_pending
                    .write()
                    .entry(page_id.to_string())
                    .or_default()
                    .splice(0..0, rest);
                break;
            }
        }
    }

    fn send_snapshot_if_connected(&self, page_id: &str) {
        let Some(sender) = self.bridge_senders.read().get(page_id).cloned() else {
            return;
        };
        let commands = self
            .snapshot_pending
            .write()
            .remove(page_id)
            .unwrap_or_default();
        for (scope, request_id) in commands {
            if sender
                .try_send(BridgeServerMessage::SnapshotRequest { scope, request_id })
                .is_err()
            {
                self.bridge_senders.write().remove(page_id);
                break;
            }
        }
    }

    fn push_live_to_page(&self, page_id: &str, message: DevtoolsLiveMessage) {
        let session_ids: Vec<String> = self
            .sessions
            .read()
            .values()
            .filter(|session| session.page_id == page_id)
            .map(|session| session.session_id.clone())
            .collect();
        let senders = self.session_senders.read();
        let mut stale_session_ids = Vec::new();
        for session_id in session_ids {
            if let Some(sender) = senders.get(&session_id) {
                if sender.try_send(message.clone()).is_err() {
                    stale_session_ids.push(session_id);
                }
            }
        }
        drop(senders);
        if !stale_session_ids.is_empty() {
            let mut senders = self.session_senders.write();
            for session_id in stale_session_ids {
                senders.remove(&session_id);
            }
        }
    }

    pub fn record_evaluate_audit(
        &self,
        page: &DebugPage,
        expression: &str,
        world: &str,
        caller_client_id: Option<String>,
        rejected_by_allowlist: bool,
    ) -> EvaluateAuditRecord {
        let record = EvaluateAuditRecord {
            ts_unix_ms: now_ms(),
            rule_id: page.matched_rule.as_ref().map(rule_id),
            target_url: page.url.clone(),
            target_page_id: page.page_id.clone(),
            caller_client_id,
            expression_sha256: sha256_hex(expression),
            expression_preview: preview(expression, 200),
            world: world.to_string(),
            rejected_by_allowlist,
        };
        tracing::info!(
            target: "bifrost_admin::devtools::audit",
            ts_unix_ms = record.ts_unix_ms,
            rule_id = record.rule_id.as_deref().unwrap_or(""),
            target_url = %record.target_url,
            target_page_id = %record.target_page_id,
            caller_client_id = record.caller_client_id.as_deref().unwrap_or(""),
            expression_sha256 = %record.expression_sha256,
            expression_preview = %record.expression_preview,
            world = %record.world,
            rejected_by_allowlist = record.rejected_by_allowlist,
            "DevTools Runtime.evaluate audit"
        );
        let mut audit = self.evaluate_audit.write();
        audit.push_back(record.clone());
        while audit.len() > self.evaluate_audit_capacity {
            audit.pop_front();
        }
        record
    }

    pub fn list_evaluate_audit(
        &self,
        limit: Option<usize>,
        since: Option<u64>,
    ) -> Vec<EvaluateAuditRecord> {
        let limit = limit
            .unwrap_or(self.evaluate_audit_capacity)
            .min(self.evaluate_audit_capacity);
        let since = since.unwrap_or(0);
        let audit = self.evaluate_audit.read();
        let mut records: Vec<EvaluateAuditRecord> = audit
            .iter()
            .rev()
            .filter(|record| record.ts_unix_ms >= since)
            .take(limit)
            .cloned()
            .collect();
        records.reverse();
        records
    }

    pub fn evaluate_audit_capacity(&self) -> usize {
        self.evaluate_audit_capacity
    }

    pub fn expression_allowed_by_page(page: &DebugPage, expression: &str) -> bool {
        page.evaluate_allowlist.is_empty()
            || page.evaluate_allowlist.iter().any(|pattern| {
                regex::Regex::new(pattern)
                    .map(|regex| regex.is_match(expression))
                    .unwrap_or(false)
            })
    }

    pub fn bridge_network(
        &self,
        page_id: &str,
        payload: BridgeNetworkPayload,
    ) -> Result<(), String> {
        let mut pages = self.pages.write();
        let page = pages
            .get_mut(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        if page.bridge_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        let event = network_event_from_input(payload.event);
        page.last_seen_at_ms = now_ms();
        if let Some(event) = event.clone() {
            merge_network_event(&mut page.network_events, event);
            let evicted = trim_vec_front(&mut page.network_events, PAGE_NETWORK_CACHE_CAPACITY);
            page.network_evicted_count = page.network_evicted_count.saturating_add(evicted as u64);
        }
        let tab_id = page.bridge_tab_id.clone();
        let url = page.url.clone();
        let origin = page.origin.clone();
        drop(pages);
        if let Some(event) = event {
            let _ = self.global_events.send(DevtoolsGlobalEvent::Network {
                page_id: page_id.to_string(),
                tab_id,
                url,
                origin,
                event: event.clone(),
            });
            self.push_live_to_page(page_id, DevtoolsLiveMessage::Network { event });
        }
        Ok(())
    }

    pub fn bridge_node_selected(
        &self,
        page_id: &str,
        payload: BridgeNodeSelectedPayload,
    ) -> Result<(), String> {
        let mut pages = self.pages.write();
        let page = pages
            .get_mut(page_id)
            .ok_or_else(|| "page not found".to_string())?;
        if page.bridge_token != payload.token {
            return Err("bridge token mismatch".to_string());
        }
        page.last_seen_at_ms = now_ms();
        let tab_id = page.bridge_tab_id.clone();
        drop(pages);
        let _ = self.global_events.send(DevtoolsGlobalEvent::NodeSelected {
            page_id: page_id.to_string(),
            tab_id,
            node_id: payload.node_id,
        });
        self.push_live_to_page(
            page_id,
            DevtoolsLiveMessage::NodeSelected {
                node_id: payload.node_id,
            },
        );
        Ok(())
    }

    pub fn list_pages(&self, online_only: bool) -> Vec<DebugPage> {
        self.prune_inactive_pages();
        let cutoff = now_ms().saturating_sub(Duration::from_secs(60).as_millis() as u64);
        let connected_page_ids: HashSet<String> =
            self.bridge_senders.read().keys().cloned().collect();
        let mut pages: Vec<DebugPage> = self
            .pages
            .read()
            .values()
            .filter(|page| {
                !online_only
                    || page.last_seen_at_ms >= cutoff
                    || connected_page_ids.contains(&page.page_id)
            })
            .cloned()
            .collect();
        pages.sort_by_key(|page| std::cmp::Reverse(page.last_seen_at_ms));
        pages
    }

    pub fn list_debuggable_pages(&self, online_only: bool) -> Vec<DebugPage> {
        let mut seen = HashSet::new();
        self.list_pages(online_only)
            .into_iter()
            .filter(|page| {
                !matches!(
                    page.state,
                    DebugPageState::Candidate | DebugPageState::Stale | DebugPageState::Denied
                )
            })
            .filter(|page| {
                let key = page
                    .bridge_tab_id
                    .as_ref()
                    .map(|tab_id| format!("tab:{tab_id}"))
                    .unwrap_or_else(|| format!("url:{}", page.url));
                seen.insert(key)
            })
            .collect()
    }

    pub fn get_page(&self, page_id: &str) -> Option<DebugPage> {
        self.prune_inactive_pages();
        self.pages.read().get(page_id).cloned()
    }

    pub fn cdp_targets(&self, online_only: bool, host: &str) -> Vec<CdpTargetInfo> {
        self.list_debuggable_pages(online_only)
            .into_iter()
            .map(|page| cdp_target_info(&page, host))
            .collect()
    }

    pub fn open_session(&self, page_id: &str) -> Result<DebugSession, String> {
        // 先在 pages 作用域内完成状态更新并构造 session，释放 pages 锁后再写入 sessions，
        // 避免 pages.write() + sessions.write() 嵌套导致与 snapshot/session_page_id 死锁。
        let session = {
            let mut pages = self.pages.write();
            let page = pages
                .get_mut(page_id)
                .ok_or_else(|| "page not found".to_string())?;
            if page.state == DebugPageState::Candidate {
                return Err("page bridge has not connected".to_string());
            }
            page.state = DebugPageState::FallbackAttached;
            page.last_seen_at_ms = now_ms();

            DebugSession {
                session_id: format!("bdt_{}", uuid::Uuid::new_v4().simple()),
                page_id: page_id.to_string(),
                adapter: page.adapter.clone(),
                mode: page.mode.clone(),
                state: "attached".to_string(),
                opened_at_ms: now_ms(),
            }
        }; // pages 锁已释放
        self.sessions
            .write()
            .insert(session.session_id.clone(), session.clone());
        Ok(session)
    }

    pub fn snapshot(&self, session_id: &str) -> Result<serde_json::Value, String> {
        // 先读取 session 中的 page_id 并释放 sessions 锁，再获取 pages 锁，
        // 避免与 open_session (pages → sessions) 形成 AB-BA 死锁。
        let page_id = {
            let sessions = self.sessions.read();
            sessions
                .get(session_id)
                .map(|s| s.page_id.clone())
                .ok_or_else(|| "session not found".to_string())?
        };
        let pages = self.pages.read();
        let page = pages
            .get(&page_id)
            .ok_or_else(|| "page not found".to_string())?;
        Ok(snapshot_for_page(page))
    }

    pub fn close_session(&self, session_id: &str) -> bool {
        self.session_senders.write().remove(session_id);
        self.sessions.write().remove(session_id).is_some()
    }

    pub fn resolve_page(&self, selector: &str) -> Result<(DebugPage, Option<String>), String> {
        self.prune_inactive_pages();
        let trimmed = selector.trim();
        if trimmed.is_empty() {
            return Err("page selector is empty".to_string());
        }
        let pages = self.pages.read();
        if let Some(page) = pages.get(trimmed) {
            return Ok((page.clone(), None));
        }
        let migrated_target = {
            let migrated = self.migrated_pages.read();
            let mut cursor = trimmed.to_string();
            let mut hops = 0;
            while hops < 8 {
                let Some((next, _)) = migrated.get(&cursor) else {
                    break;
                };
                if next == &cursor {
                    break;
                }
                cursor = next.clone();
                hops += 1;
            }
            (cursor != trimmed).then_some(cursor)
        };
        if let Some(target_id) = migrated_target {
            if let Some(page) = pages.get(&target_id) {
                return Ok((page.clone(), Some(trimmed.to_string())));
            }
        }
        let mut tab_matches: Vec<&DebugPage> = pages
            .values()
            .filter(|page| {
                page.bridge_tab_id.as_deref() == Some(trimmed)
                    && !matches!(
                        page.state,
                        DebugPageState::Candidate | DebugPageState::Stale | DebugPageState::Denied
                    )
            })
            .collect();
        if tab_matches.len() == 1 {
            return Ok((tab_matches.remove(0).clone(), None));
        }
        let mut prefix_matches: Vec<&DebugPage> = pages
            .values()
            .filter(|page| {
                page.page_id.starts_with(trimmed)
                    && !matches!(
                        page.state,
                        DebugPageState::Candidate | DebugPageState::Stale | DebugPageState::Denied
                    )
            })
            .collect();
        if prefix_matches.len() == 1 {
            return Ok((prefix_matches.remove(0).clone(), None));
        }
        if prefix_matches.len() > 1 {
            return Err(format!("ambiguous page prefix: {trimmed}"));
        }
        Err("page not found".to_string())
    }

    pub fn page_summary(&self, page: &DebugPage) -> PageSummaryCounts {
        let console_error_count = page
            .console_messages
            .iter()
            .filter(|m| m.level.eq_ignore_ascii_case("error"))
            .count();
        let console_warn_count = page
            .console_messages
            .iter()
            .filter(|m| {
                m.level.eq_ignore_ascii_case("warn") || m.level.eq_ignore_ascii_case("warning")
            })
            .count();
        let network_error_count = page
            .network_events
            .iter()
            .filter(|e| e.status.map(|s| s == 0 || s >= 400).unwrap_or(false))
            .count();
        let (cookies_count, local_storage_count, session_storage_count) = page
            .storage_snapshot
            .as_ref()
            .map(|s| {
                (
                    s.cookies.len(),
                    s.local_storage.len(),
                    s.session_storage.len(),
                )
            })
            .unwrap_or((0, 0, 0));
        let bridge_connected = self.bridge_senders.read().contains_key(&page.page_id);
        PageSummaryCounts {
            console_count: page.console_messages.len(),
            console_error_count,
            console_warn_count,
            network_count: page.network_events.len(),
            network_error_count,
            has_dom: page.dom_tree.is_some() || page.dom_snapshot.is_some(),
            dom_updated_at_ms: page.dom_updated_at_ms,
            cookies_count,
            local_storage_count,
            session_storage_count,
            bridge_connected,
        }
    }

    pub fn status_summary(&self) -> DevtoolsStatusSummary {
        self.prune_inactive_pages();
        let pages = self.pages.read();
        let mut online_pages = 0usize;
        let mut attached_pages = 0usize;
        let mut candidate_pages = 0usize;
        let mut stale_pages = 0usize;
        let mut denied_pages = 0usize;
        for page in pages.values() {
            match page.state {
                DebugPageState::Discoverable => online_pages += 1,
                DebugPageState::FallbackAttached => {
                    online_pages += 1;
                    attached_pages += 1;
                }
                DebugPageState::Candidate => candidate_pages += 1,
                DebugPageState::Stale => stale_pages += 1,
                DebugPageState::Denied => denied_pages += 1,
            }
        }
        drop(pages);
        DevtoolsStatusSummary {
            online_pages,
            attached_pages,
            candidate_pages,
            stale_pages,
            denied_pages,
            connected_bridges: self.bridge_senders.read().len(),
            active_sessions: self.sessions.read().len(),
            evaluate_audit_count: self.evaluate_audit.read().len(),
            evaluate_audit_capacity: self.evaluate_audit_capacity,
        }
    }

    pub fn page_snapshot(
        &self,
        page_selector: &str,
        scope: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let (page, migrated_from) = self.resolve_page(page_selector)?;
        let mut value = scoped_snapshot_for_page(&page, scope);
        if let Some(from) = migrated_from {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("migrated_from".to_string(), serde_json::Value::String(from));
            }
        }
        Ok(value)
    }

    pub async fn refresh_page_snapshot(
        &self,
        page_selector: &str,
        scope: Option<String>,
        wait_ms: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let (page, migrated_from) = self.resolve_page(page_selector)?;
        let page_id = page.page_id.clone();
        let request_id = format!("req_{}", uuid::Uuid::new_v4().simple());
        let (tx, rx) = oneshot::channel();
        self.snapshot_waiters.write().insert(request_id.clone(), tx);
        if let Some(sender) = self.bridge_senders.read().get(&page_id).cloned() {
            if sender
                .try_send(BridgeServerMessage::SnapshotRequest {
                    scope: scope.clone(),
                    request_id: Some(request_id.clone()),
                })
                .is_err()
            {
                self.snapshot_waiters.write().remove(&request_id);
                return Err("page bridge websocket is not connected".to_string());
            }
        } else if page.bridge_transport.as_deref() == Some("http_poll") {
            self.snapshot_pending
                .write()
                .entry(page_id.clone())
                .or_default()
                .push((scope.clone(), Some(request_id.clone())));
        } else {
            self.snapshot_waiters.write().remove(&request_id);
            return Err("page bridge websocket is not connected".to_string());
        }
        let wait = Duration::from_millis(
            wait_ms
                .unwrap_or(DEFAULT_REFRESH_WAIT_MS)
                .clamp(100, MAX_REFRESH_WAIT_MS),
        );
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(mut snapshot)) => {
                if let Some(from) = migrated_from {
                    if let Some(obj) = snapshot.as_object_mut() {
                        obj.insert("migrated_from".to_string(), serde_json::Value::String(from));
                    }
                }
                Ok(snapshot)
            }
            _ => {
                self.snapshot_waiters.write().remove(&request_id);
                Err("snapshot refresh timed out".to_string())
            }
        }
    }

    pub fn request_snapshot_refresh(
        &self,
        session_id: &str,
        scope: Option<String>,
    ) -> Result<(), String> {
        let page_id = self.session_page_id(session_id)?;
        let Some(sender) = self.bridge_senders.read().get(&page_id).cloned() else {
            return Err("page bridge websocket is not connected".to_string());
        };
        sender
            .try_send(BridgeServerMessage::SnapshotRequest {
                scope,
                request_id: None,
            })
            .map_err(|_| "page bridge websocket is not connected".to_string())
    }

    pub async fn command(
        &self,
        session_id: &str,
        command: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let page_id = self.session_page_id(session_id)?;
        self.command_for_page(&page_id, command, params, None).await
    }

    pub async fn command_for_page(
        &self,
        page_selector: &str,
        command: &str,
        params: serde_json::Value,
        caller_client_id: Option<String>,
    ) -> Result<serde_json::Value, String> {
        let (page, _migrated_from) = self.resolve_page(page_selector)?;
        let page_id = page.page_id.clone();
        let timeout_ms = params
            .get("timeout_ms")
            .and_then(|value| value.as_u64())
            .unwrap_or(DEFAULT_EVAL_TIMEOUT_MS);
        match command {
            "dom.snapshot" | "console.messages" => {
                let scope = if command == "dom.snapshot" {
                    Some("elements".to_string())
                } else {
                    Some("console".to_string())
                };
                match self
                    .refresh_page_snapshot(&page_id, scope, Some(timeout_ms.min(3_000)))
                    .await
                {
                    Ok(_) => self.page_snapshot(&page_id, None),
                    Err(err) if err == "page bridge websocket is not connected" => Err(err),
                    Err(_) => {
                        let mut cached = self.page_snapshot(&page_id, None)?;
                        if let Some(obj) = cached.as_object_mut() {
                            obj.insert("stale".to_string(), serde_json::Value::Bool(true));
                        }
                        Ok(cached)
                    }
                }
            }
            "dom.query" | "dom.get" | "dom.styles" => {
                let action = command.strip_prefix("dom.").unwrap_or("query").to_string();
                let props: Vec<String> = params
                    .get("props")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let dom_cmd = BridgeDomQueryCommand {
                    eval_id: 0,
                    action,
                    selector: params
                        .get("selector")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    node_id: params
                        .get("node_id")
                        .or_else(|| params.get("nodeId"))
                        .and_then(|v| v.as_u64()),
                    text: params
                        .get("text")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    limit: params
                        .get("limit")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize),
                    include_rect: params
                        .get("include_rect")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    include_attrs: params
                        .get("include_attrs")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true),
                    outer_html: params
                        .get("outer_html")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    max_chars: params
                        .get("max_chars")
                        .and_then(|v| v.as_u64())
                        .map(|n| n as usize),
                    props,
                    all_styles: params
                        .get("all_styles")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                };
                let (eval_id, rx) = self.send_dom_query_with_waiter(&page_id, dom_cmd)?;
                let result = self
                    .await_eval_waiter(eval_id, rx, timeout_ms, "dom query timed out")
                    .await?;
                result
            }
            "dom.highlight" => {
                let node_id = params
                    .get("node_id")
                    .or_else(|| params.get("nodeId"))
                    .and_then(|value| value.as_u64())
                    .ok_or_else(|| "missing node_id".to_string())?;
                self.queue_overlay(&page_id, BridgeOverlayCommand::HighlightNode { node_id })?;
                Ok(serde_json::json!({"highlighted": true, "node_id": node_id}))
            }
            "dom.hide_highlight" => {
                self.queue_overlay(&page_id, BridgeOverlayCommand::HideHighlight)?;
                Ok(serde_json::json!({"hidden": true}))
            }
            "dom.inspect" => {
                self.queue_overlay(&page_id, BridgeOverlayCommand::StartInspect)?;
                Ok(serde_json::json!({"inspecting": true}))
            }
            "storage.set" => {
                if page.mode != DevtoolsMode::Control {
                    return Err(
                        "requires_control: page is in read-only mode (devtools://mode=read)"
                            .to_string(),
                    );
                }
                let area = params
                    .get("area")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "missing area".to_string())?;
                let key = params
                    .get("key")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "missing key".to_string())?;
                let value = params
                    .get("value")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "missing value".to_string())?;
                let path_opt = params.get("path").and_then(|v| v.as_str());
                let domain_opt = params.get("domain").and_then(|v| v.as_str());
                let expression = storage_set_expression(area, key, value, path_opt, domain_opt)?;
                self.record_evaluate_audit(
                    &page,
                    &format!("storage.set({area}, {key})"),
                    "storage",
                    caller_client_id,
                    false,
                );
                let (eval_id, rx) = self.queue_eval_with_waiter(&page_id, expression, None)?;
                let result = self
                    .await_eval_waiter(eval_id, rx, timeout_ms, "storage update timed out")
                    .await?;
                result?;
                Ok(serde_json::json!({"updated": true, "area": area, "key": key}))
            }
            "storage.delete" | "storage.remove" => {
                if page.mode != DevtoolsMode::Control {
                    return Err(
                        "requires_control: page is in read-only mode (devtools://mode=read)"
                            .to_string(),
                    );
                }
                let area = params
                    .get("area")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "missing area".to_string())?;
                let key = params
                    .get("key")
                    .and_then(|value| value.as_str())
                    .ok_or_else(|| "missing key".to_string())?;
                let path_opt = params.get("path").and_then(|v| v.as_str());
                let domain_opt = params.get("domain").and_then(|v| v.as_str());
                let expression = storage_delete_expression(area, key, path_opt, domain_opt)?;
                self.record_evaluate_audit(
                    &page,
                    &format!("storage.delete({area}, {key})"),
                    "storage",
                    caller_client_id,
                    false,
                );
                let (eval_id, rx) = self.queue_eval_with_waiter(&page_id, expression, None)?;
                let result = self
                    .await_eval_waiter(eval_id, rx, timeout_ms, "storage delete timed out")
                    .await?;
                result?;
                Ok(serde_json::json!({"deleted": true, "area": area, "key": key}))
            }
            "runtime.evaluate" => {
                if page.mode != DevtoolsMode::Control {
                    return Err(
                        "requires_control: page is in read-only mode (devtools://mode=read)"
                            .to_string(),
                    );
                }
                let expression = params
                    .get("expression")
                    .and_then(|value| value.as_str())
                    .unwrap_or_default()
                    .to_string();
                let max_result_chars = params
                    .get("max_result_chars")
                    .and_then(|value| value.as_u64())
                    .map(|n| (n as usize).clamp(64, 262_144));
                if !Self::expression_allowed_by_page(&page, &expression) {
                    self.record_evaluate_audit(&page, &expression, "main", caller_client_id, true);
                    return Err("evaluate not in allowlist".to_string());
                }
                self.record_evaluate_audit(&page, &expression, "main", caller_client_id, false);
                let (eval_id, rx) =
                    self.queue_eval_with_waiter(&page_id, expression, max_result_chars)?;
                let result = self
                    .await_eval_waiter(eval_id, rx, timeout_ms, "evaluation timed out")
                    .await?;
                Ok(match result {
                    Ok(result) => result,
                    Err(exception) => serde_json::json!({
                        "type": "undefined",
                        "description": "undefined",
                        "exception": exception,
                        "exceptionDetails": {
                            "text": exception,
                            "exception": {
                                "type": "string",
                                "value": exception,
                                "description": exception
                            }
                        }
                    }),
                })
            }
            other => Err(format!("unsupported command: {other}")),
        }
    }

    fn session_page_id(&self, session_id: &str) -> Result<String, String> {
        // 先读取 session 中的 page_id 并释放 sessions 锁，再获取 pages 锁，
        // 避免与 open_session (pages → sessions) 形成 AB-BA 死锁。
        let page_id = {
            let sessions = self.sessions.read();
            sessions
                .get(session_id)
                .map(|s| s.page_id.clone())
                .ok_or_else(|| "session not found".to_string())?
        };
        let pages = self.pages.read();
        let page = pages
            .get(&page_id)
            .ok_or_else(|| "page not found".to_string())?;
        Ok(page.page_id.clone())
    }

    fn migrate_page_references(&self, old_page_id: &str, new_page_id: &str) {
        if old_page_id == new_page_id {
            return;
        }
        self.migrated_pages
            .write()
            .insert(old_page_id.to_string(), (new_page_id.to_string(), now_ms()));
        for session in self.sessions.write().values_mut() {
            if session.page_id == old_page_id {
                session.page_id = new_page_id.to_string();
            }
        }
        move_pending_commands(&mut self.eval_pending.write(), old_page_id, new_page_id);
        move_pending_commands(
            &mut self.dom_query_pending.write(),
            old_page_id,
            new_page_id,
        );
        move_pending_commands(&mut self.overlay_pending.write(), old_page_id, new_page_id);
        move_pending_commands(&mut self.snapshot_pending.write(), old_page_id, new_page_id);
        let mut bridge_senders = self.bridge_senders.write();
        if let Some(sender) = bridge_senders.remove(old_page_id) {
            bridge_senders
                .entry(new_page_id.to_string())
                .or_insert(sender);
        }
        let mut seen_seqs = self.bridge_seen_seqs.write();
        if let Some(seqs) = seen_seqs.remove(old_page_id) {
            seen_seqs.entry(new_page_id.to_string()).or_insert(seqs);
        }
    }

    fn prune_inactive_pages(&self) {
        let now = now_ms();
        let cutoff = now.saturating_sub(Duration::from_secs(60).as_millis() as u64);
        let disconnected_cutoff = now.saturating_sub(DISCONNECTED_PAGE_TTL_MS);
        let connected: HashSet<String> = self.bridge_senders.read().keys().cloned().collect();
        let mut stale_page_ids = Vec::new();
        self.pages.write().retain(|page_id, page| {
            let keep = if connected.contains(page_id) {
                true
            } else if matches!(
                page.state,
                DebugPageState::Candidate | DebugPageState::Stale
            ) {
                page.last_seen_at_ms >= cutoff
            } else {
                page.last_seen_at_ms >= disconnected_cutoff
            };
            if !keep {
                stale_page_ids.push(page_id.clone());
            }
            keep
        });
        if !stale_page_ids.is_empty() {
            self.bridge_seen_seqs
                .write()
                .retain(|page_id, _| !stale_page_ids.contains(page_id));
            self.eval_pending
                .write()
                .retain(|page_id, _| !stale_page_ids.contains(page_id));
            self.dom_query_pending
                .write()
                .retain(|page_id, _| !stale_page_ids.contains(page_id));
            self.overlay_pending
                .write()
                .retain(|page_id, _| !stale_page_ids.contains(page_id));
            self.snapshot_pending
                .write()
                .retain(|page_id, _| !stale_page_ids.contains(page_id));
        }
        let migration_cutoff = now_ms().saturating_sub(MIGRATED_PAGE_TTL_MS);
        self.migrated_pages
            .write()
            .retain(|_, (_, ts)| *ts >= migration_cutoff);
        let session_cutoff = now_ms().saturating_sub(IDLE_SESSION_TTL_MS);
        let live_pages: HashSet<String> = self.pages.read().keys().cloned().collect();
        let active_ws: HashSet<String> = self.session_senders.read().keys().cloned().collect();
        self.sessions.write().retain(|session_id, session| {
            active_ws.contains(session_id)
                || (live_pages.contains(&session.page_id) && session.opened_at_ms >= session_cutoff)
        });
    }
}

pub fn bridge_command_queue_capacity() -> usize {
    BRIDGE_COMMAND_QUEUE_CAPACITY
}

pub fn session_live_queue_capacity() -> usize {
    SESSION_LIVE_QUEUE_CAPACITY
}

impl Default for BrowserDebugBroker {
    fn default() -> Self {
        Self::new()
    }
}

fn capture_window_for_page(page: &DebugPage) -> DevtoolsCaptureWindow {
    DevtoolsCaptureWindow {
        recording_since_ms: page.recording_since_ms,
        dom_version: page.dom_version,
        console_buffer_capacity: PAGE_CONSOLE_CACHE_CAPACITY,
        console_evicted_count: page.console_evicted_count,
        network_buffer_capacity: PAGE_NETWORK_CACHE_CAPACITY,
        network_evicted_count: page.network_evicted_count,
        bridge_transport: page
            .bridge_transport
            .clone()
            .unwrap_or_else(|| "disconnected".to_string()),
    }
}

fn push_console_message_deduped(page: &mut DebugPage, message: ConsoleMessage) -> bool {
    if let Some(msg_id) = message.msg_id {
        if page
            .console_messages
            .iter()
            .rev()
            .take(PAGE_CONSOLE_CACHE_CAPACITY)
            .any(|existing| existing.msg_id == Some(msg_id))
        {
            return false;
        }
    } else if page.console_messages.iter().rev().take(64).any(|existing| {
        existing.msg_id.is_none()
            && existing.at_ms == message.at_ms
            && existing.level == message.level
            && existing.text == message.text
            && existing.raw == message.raw
    }) {
        return false;
    }
    page.console_messages.push(message);
    let evicted = trim_vec_front(&mut page.console_messages, PAGE_CONSOLE_CACHE_CAPACITY);
    page.console_evicted_count = page.console_evicted_count.saturating_add(evicted as u64);
    true
}

fn snapshot_for_page(page: &DebugPage) -> serde_json::Value {
    serde_json::json!({
        "page": page,
        "capture_window": capture_window_for_page(page),
        "console": &page.console_messages,
        "dom_snapshot": &page.dom_snapshot,
        "dom_tree": &page.dom_tree,
        "network": &page.network_events,
        "storage": &page.storage_snapshot,
    })
}

fn scoped_snapshot_for_page(page: &DebugPage, scope: Option<&str>) -> serde_json::Value {
    let normalized = match scope.unwrap_or("full") {
        "dom" | "dom.snapshot" | "elements" => "elements",
        "console" | "console.messages" => "console",
        "network" => "network",
        "storage" | "cookie" | "cookies" | "local_storage" | "session_storage" => "storage",
        _ => "full",
    };
    let mut map = serde_json::Map::new();
    map.insert(
        "page".to_string(),
        serde_json::to_value(page).unwrap_or(serde_json::Value::Null),
    );
    map.insert(
        "scope".to_string(),
        serde_json::Value::String(normalized.to_string()),
    );
    map.insert(
        "snapshot_at_ms".to_string(),
        serde_json::Value::from(now_ms()),
    );
    map.insert(
        "capture_window".to_string(),
        serde_json::to_value(capture_window_for_page(page)).unwrap_or(serde_json::Value::Null),
    );
    if normalized == "full" || normalized == "elements" {
        map.insert(
            "dom_snapshot".to_string(),
            serde_json::to_value(&page.dom_snapshot).unwrap_or(serde_json::Value::Null),
        );
        map.insert(
            "dom_tree".to_string(),
            serde_json::to_value(&page.dom_tree).unwrap_or(serde_json::Value::Null),
        );
        map.insert(
            "dom_updated_at_ms".to_string(),
            serde_json::Value::from(page.dom_updated_at_ms),
        );
    }
    if normalized == "full" || normalized == "console" {
        map.insert(
            "console".to_string(),
            serde_json::to_value(&page.console_messages).unwrap_or_else(|_| serde_json::json!([])),
        );
    }
    if normalized == "full" || normalized == "network" {
        map.insert(
            "network".to_string(),
            serde_json::to_value(&page.network_events).unwrap_or_else(|_| serde_json::json!([])),
        );
    }
    if normalized == "full" || normalized == "storage" {
        map.insert(
            "storage".to_string(),
            serde_json::to_value(&page.storage_snapshot).unwrap_or(serde_json::Value::Null),
        );
    }
    serde_json::Value::Object(map)
}

fn trim_vec_front<T>(items: &mut Vec<T>, capacity: usize) -> usize {
    if capacity == 0 {
        let count = items.len();
        items.clear();
        return count;
    }
    if items.len() > capacity {
        let remove_count = items.len() - capacity;
        items.drain(0..remove_count);
        return remove_count;
    }
    0
}

fn snapshot_from_bridge_payload(
    page: &DebugPage,
    payload: BridgeHelloPayload,
) -> serde_json::Value {
    let mut value = serde_json::json!({ "page": page });
    if let serde_json::Value::Object(ref mut object) = value {
        if let Some(scope) = payload.scope {
            object.insert("scope".to_string(), serde_json::Value::String(scope));
        }
        if payload.dom_snapshot.is_some() || payload.dom_tree.is_some() {
            object.insert(
                "dom_snapshot".to_string(),
                serde_json::to_value(payload.dom_snapshot).unwrap_or(serde_json::Value::Null),
            );
            object.insert(
                "dom_tree".to_string(),
                serde_json::to_value(payload.dom_tree).unwrap_or(serde_json::Value::Null),
            );
        }
        if let Some(storage) = payload.storage {
            object.insert(
                "storage".to_string(),
                serde_json::to_value(storage).unwrap_or(serde_json::Value::Null),
            );
        }
        if !payload.console.is_empty() {
            object.insert(
                "console".to_string(),
                serde_json::to_value(payload.console).unwrap_or_else(|_| serde_json::json!([])),
            );
        }
        if !payload.network.is_empty() {
            let events: Vec<NetworkEvent> = payload
                .network
                .into_iter()
                .filter_map(network_event_from_input)
                .collect();
            object.insert(
                "network".to_string(),
                serde_json::to_value(events).unwrap_or_else(|_| serde_json::json!([])),
            );
        }
    }
    value
}

fn move_pending_commands<T>(
    pending: &mut HashMap<String, Vec<T>>,
    old_page_id: &str,
    new_page_id: &str,
) {
    let Some(mut old_commands) = pending.remove(old_page_id) else {
        return;
    };
    pending
        .entry(new_page_id.to_string())
        .or_default()
        .append(&mut old_commands);
}

fn validate_cookie_key(key: &str) -> Result<(), String> {
    if key.trim().is_empty()
        || key.contains(';')
        || key.contains('=')
        || key.contains('\n')
        || key.contains('\n')
    {
        return Err("invalid cookie key".to_string());
    }
    Ok(())
}

fn sanitize_cookie_attr(
    raw: Option<&str>,
    fallback: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(val) = raw.map(str::trim).filter(|v| !v.is_empty()).or(fallback) else {
        return Ok(None);
    };
    if val.contains(';') || val.contains('\n') || val.contains('\n') {
        return Err("invalid cookie attribute".to_string());
    }
    Ok(Some(val.to_string()))
}

fn storage_set_expression(
    area: &str,
    key: &str,
    value: &str,
    path: Option<&str>,
    domain: Option<&str>,
) -> Result<String, String> {
    let key_json = serde_json::to_string(key).map_err(|err| err.to_string())?;
    let value_json = serde_json::to_string(value).map_err(|err| err.to_string())?;
    match area {
        "cookie" | "cookies" => {
            validate_cookie_key(key)?;
            if value.contains(';') || value.contains('\n') || value.contains('\n') {
                return Err("cookie value must not contain ';' or newlines".to_string());
            }
            let cookie_path =
                sanitize_cookie_attr(path, Some("/"))?.unwrap_or_else(|| "/".to_string());
            let mut attrs = format!("; path={cookie_path}");
            if let Some(d) = sanitize_cookie_attr(domain, None)? {
                attrs.push_str(&format!("; domain={d}"));
            }
            let attrs_json = serde_json::to_string(&attrs).map_err(|err| err.to_string())?;
            Ok(format!(
                "document.cookie = {key_json} + '=' + {value_json} + {attrs_json}; window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__ && window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__(); document.cookie"
            ))
        }
        "local_storage" | "localStorage" => Ok(format!(
            "localStorage.setItem({key_json}, {value_json}); window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__ && window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__(); localStorage.getItem({key_json})"
        )),
        "session_storage" | "sessionStorage" => Ok(format!(
            "sessionStorage.setItem({key_json}, {value_json}); window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__ && window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__(); sessionStorage.getItem({key_json})"
        )),
        other => Err(format!("unsupported storage area: {other}")),
    }
}

fn storage_delete_expression(
    area: &str,
    key: &str,
    path: Option<&str>,
    domain: Option<&str>,
) -> Result<String, String> {
    let key_json = serde_json::to_string(key).map_err(|err| err.to_string())?;
    match area {
        "cookie" | "cookies" => {
            validate_cookie_key(key)?;
            let cookie_path =
                sanitize_cookie_attr(path, Some("/"))?.unwrap_or_else(|| "/".to_string());
            let mut attrs = format!("; path={cookie_path}; expires=Thu, 01 Jan 1970 00:00:00 GMT");
            if let Some(d) = sanitize_cookie_attr(domain, None)? {
                attrs.push_str(&format!("; domain={d}"));
            }
            let attrs_json = serde_json::to_string(&attrs).map_err(|err| err.to_string())?;
            Ok(format!(
                "document.cookie = {key_json} + '=' + {attrs_json}; window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__ && window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__(); document.cookie"
            ))
        }
        "local_storage" | "localStorage" => Ok(format!(
            "localStorage.removeItem({key_json}); window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__ && window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__(); null"
        )),
        "session_storage" | "sessionStorage" => Ok(format!(
            "sessionStorage.removeItem({key_json}); window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__ && window.__BIFROST_DEVTOOLS_BRIDGE_SYNC_STORAGE__(); null"
        )),
        other => Err(format!("unsupported storage area: {other}")),
    }
}

fn rule_id(rule: &MatchedDevtoolsRule) -> String {
    match rule.line {
        Some(line) => format!("{}:{line}", rule.pattern),
        None => rule.pattern.clone(),
    }
}

fn sha256_hex(value: &str) -> String {
    let digest = digest::digest(&digest::SHA256, value.as_bytes());
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn preview(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

pub fn cdp_target_info(page: &DebugPage, host: &str) -> CdpTargetInfo {
    let ws_path = format!("/_bifrost/api/devtools/cdp/{}", page.page_id);
    CdpTargetInfo {
        id: page.page_id.clone(),
        target_type: "page".to_string(),
        title: page
            .title
            .clone()
            .unwrap_or_else(|| "(untitled)".to_string()),
        url: page.url.clone(),
        web_socket_debugger_url: format!("ws://{host}{ws_path}"),
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
#[path = "devtools_tests.rs"]
mod tests;
