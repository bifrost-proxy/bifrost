use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_script::ScriptInfo;
use dashmap::DashMap;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tracing::debug;

use crate::traffic::TrafficSummary;
use crate::traffic_db::{
    Direction, QueryParams, TrafficStatisticsSnapshot, TrafficStoreEvent, TrafficSummaryCompact,
};

static CLIENT_ID_COUNTER: AtomicU64 = AtomicU64::new(1);
const PUSH_CHANNEL_CAPACITY: usize = 64;
pub const MAX_SUBSCRIBED_IDS: usize = 500;
pub const MAX_CLIENT_CHANNELS: usize = 3;
pub const MAX_ID_LEN: usize = 256;
pub const MAX_SETTINGS_SCOPES: usize = 16;
pub const TRAFFIC_PENDING_REFRESH_INTERVAL_MS: u64 = 2_000;
const TRAFFIC_STATISTICS_PUSH_INTERVAL_MS: u64 = 1_000;
pub const TRAFFIC_DELTA_BATCH_LIMIT: usize = 500;
pub const TRAFFIC_RECONNECT_WINDOW_LIMIT: usize = 1_000;

pub const SETTINGS_SCOPE_PROXY_SETTINGS: &str = "proxy_settings";
pub const SETTINGS_SCOPE_TLS_CONFIG: &str = "tls_config";
pub const SETTINGS_SCOPE_PERFORMANCE_CONFIG: &str = "performance_config";
pub const SETTINGS_SCOPE_CERT_INFO: &str = "cert_info";
pub const SETTINGS_SCOPE_PROXY_ADDRESS: &str = "proxy_address";
pub const SETTINGS_SCOPE_SYSTEM_PROXY: &str = "system_proxy";
pub const SETTINGS_SCOPE_CLI_PROXY: &str = "cli_proxy";
pub const SETTINGS_SCOPE_WHITELIST_STATUS: &str = "whitelist_status";
pub const SETTINGS_SCOPE_PENDING_AUTHORIZATIONS: &str = "pending_authorizations";
pub const SETTINGS_SCOPE_PENDING_IP_TLS: &str = "pending_ip_tls";
pub const SETTINGS_SCOPE_CLIENT_TRUST: &str = "client_trust";
pub const SETTINGS_SCOPE_NOTIFICATIONS: &str = "notifications";
pub const SETTINGS_SCOPE_TRUST_PROBE: &str = "trust_probe";
pub const SETTINGS_SCOPE_MOBILE_DEVICES: &str = "mobile_devices";

#[doc(hidden)]
pub fn generate_client_id() -> u64 {
    CLIENT_ID_COUNTER.fetch_add(1, Ordering::Relaxed)
}

#[doc(hidden)]
pub fn is_pending_traffic_record(record: &TrafficSummaryCompact) -> bool {
    (record.s == 0 && record.vpn.is_none())
        || ((record.is_websocket() || record.is_sse() || record.is_tunnel())
            && record.ss.as_ref().map(|s| s.is_open).unwrap_or(false))
}

#[doc(hidden)]
pub fn dedupe_compact_records_keep_latest(
    records: Vec<TrafficSummaryCompact>,
) -> Vec<TrafficSummaryCompact> {
    if records.len() <= 1 {
        return records;
    }

    let mut seen = HashSet::with_capacity(records.len());
    let mut deduped_reversed = Vec::with_capacity(records.len());

    for record in records.into_iter().rev() {
        if seen.insert(record.id.clone()) {
            deduped_reversed.push(record);
        }
    }

    deduped_reversed.reverse();
    deduped_reversed
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum PushMessage {
    #[serde(rename = "plugins_changed")]
    PluginsChanged,
    #[serde(rename = "traffic_updates")]
    TrafficUpdates(TrafficUpdatesData),

    #[serde(rename = "traffic_delta")]
    TrafficDelta(TrafficDeltaData),

    #[serde(rename = "traffic_deleted")]
    TrafficDeleted(TrafficDeletedData),

    #[serde(rename = "traffic_statistics")]
    TrafficStatistics(TrafficStatisticsSnapshot),

    #[serde(rename = "overview_update")]
    OverviewUpdate(OverviewData),

    #[serde(rename = "metrics_update")]
    MetricsUpdate(MetricsData),

    #[serde(rename = "history_update")]
    HistoryUpdate(HistoryData),

    #[serde(rename = "values_update")]
    ValuesUpdate(ValuesData),

    #[serde(rename = "scripts_update")]
    ScriptsUpdate(ScriptsData),

    #[serde(rename = "settings_update")]
    SettingsUpdate(SettingsUpdateData),

    #[serde(rename = "replay_saved_requests_update")]
    ReplaySavedRequestsUpdate(ReplaySavedRequestsData),

    #[serde(rename = "replay_groups_update")]
    ReplayGroupsUpdate(ReplayGroupsData),

    #[serde(rename = "connected")]
    Connected(ConnectedData),

    #[serde(rename = "error")]
    Error(ErrorData),

    #[serde(rename = "replay_request_updated")]
    ReplayRequestUpdated(ReplayRequestUpdatedData),

    #[serde(rename = "replay_history_updated")]
    ReplayHistoryUpdated(ReplayHistoryUpdatedData),

    #[serde(rename = "disconnect")]
    Disconnect(DisconnectData),

    #[serde(rename = "notification")]
    Notification(NotificationPushData),

    #[serde(rename = "breakpoint_paused")]
    BreakpointPaused(BreakpointPausedPushData),

    #[serde(rename = "breakpoint_settings_updated")]
    BreakpointSettingsUpdated(BreakpointSettingsPushData),

    #[serde(rename = "breakpoint_resumed")]
    BreakpointResumed(BreakpointResumedPushData),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficUpdatesData {
    pub new_records: Vec<TrafficSummary>,
    pub updated_records: Vec<TrafficSummary>,
    pub has_more: bool,
    pub server_total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficDeltaData {
    pub inserts: Vec<TrafficSummaryCompact>,
    pub updates: Vec<TrafficSummaryCompact>,
    pub has_more: bool,
    pub server_total: usize,
    pub server_sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_epoch: Option<String>,
    pub oldest_sequence: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
#[doc(hidden)]
pub struct TrafficDeltaMetadata {
    pub has_more: bool,
    pub server_total: usize,
    pub server_sequence: u64,
    pub oldest_sequence: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficDeletedData {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverviewData {
    pub system: serde_json::Value,
    pub metrics: serde_json::Value,
    pub rules: RulesInfo,
    pub traffic: TrafficInfo,
    pub server: ServerInfo,
    pub pending_authorizations: usize,
    pub pending_ip_tls: usize,
    pub untrusted_clients: usize,
    pub unread_notifications: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RulesInfo {
    pub total: usize,
    pub enabled: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrafficInfo {
    pub recorded: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub port: u16,
    pub admin_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricsData {
    pub metrics: serde_json::Value,
    pub recorded_traffic: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryData {
    pub history: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValueItemData {
    pub name: String,
    pub value: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValuesData {
    pub values: Vec<ValueItemData>,
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptsData {
    pub request: Vec<ScriptInfo>,
    pub response: Vec<ScriptInfo>,
    pub decode: Vec<ScriptInfo>,
    pub parser: Vec<ScriptInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsUpdateData {
    pub scope: String,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaySavedRequestsData {
    pub requests: Vec<serde_json::Value>,
    pub total: usize,
    pub max_requests: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayGroupsData {
    pub groups: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayRequestUpdatedData {
    pub action: String,
    pub request_id: Option<String>,
    pub group_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayHistoryUpdatedData {
    pub action: String,
    pub request_id: Option<String>,
    pub history_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectedData {
    pub client_id: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorData {
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisconnectData {
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotificationPushData {
    pub notification_type: String,
    pub title: String,
    pub message: String,
    pub metadata: Option<serde_json::Value>,
    pub unread_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BreakpointPausedPushData {
    pub phase: String, // "request" or "response"
    pub request_id: String,
    pub method: Option<String>,
    pub url: Option<String>,
    pub status: Option<u16>,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
    #[serde(default)]
    pub body_encoding: String,
    #[serde(default)]
    pub body_representation: String,
    pub body_omitted: bool,
    pub body_size: Option<usize>,
    pub max_body_bytes: usize,
    pub content_encoding: Option<String>,
    pub paused_at_ms: u64,
    pub deadline_at_ms: u64,
    pub server_now_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakpointSettingsPushData {
    pub enabled: bool,
    pub max_body_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakpointResumedPushData {
    pub request_id: String,
    pub phase: String,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClientSubscription {
    #[serde(default)]
    pub last_traffic_id: Option<String>,
    #[serde(default)]
    pub last_sequence: Option<u64>,
    #[serde(default)]
    pub pending_ids: Vec<String>,
    #[serde(default)]
    pub need_traffic: bool,
    #[serde(default)]
    pub need_overview: bool,
    #[serde(default)]
    pub need_metrics: bool,
    #[serde(default)]
    pub need_history: bool,
    #[serde(default)]
    pub need_values: bool,
    #[serde(default)]
    pub need_scripts: bool,
    #[serde(default)]
    pub need_replay_saved_requests: bool,
    #[serde(default)]
    pub need_replay_groups: bool,
    #[serde(default)]
    pub settings_scopes: Vec<String>,
    #[serde(default = "default_history_limit")]
    pub history_limit: usize,
    #[serde(default = "default_metrics_interval_ms")]
    pub metrics_interval_ms: u64,
}

#[doc(hidden)]
pub fn default_history_limit() -> usize {
    60
}

#[doc(hidden)]
pub fn default_metrics_interval_ms() -> u64 {
    1000
}

pub const METRICS_INTERVAL_MIN_MS: u64 = 1000;
pub const METRICS_INTERVAL_MAX_MS: u64 = 5000;

impl Default for ClientSubscription {
    fn default() -> Self {
        Self {
            last_traffic_id: None,
            last_sequence: None,
            pending_ids: Vec::new(),
            need_traffic: false,
            need_overview: false,
            need_metrics: false,
            need_history: false,
            need_values: false,
            need_scripts: false,
            need_replay_saved_requests: false,
            need_replay_groups: false,
            settings_scopes: Vec::new(),
            history_limit: default_history_limit(),
            metrics_interval_ms: default_metrics_interval_ms(),
        }
    }
}

pub struct PushClient {
    pub id: u64,
    pub client_key: String,
    pub sender: mpsc::Sender<PushMessage>,
    pub subscription: RwLock<ClientSubscription>,
    traffic_bootstrap_subscription: Mutex<Option<ClientSubscription>>,
    traffic_statistics_last_sent: Mutex<Option<Instant>>,
    metrics_last_sent: Mutex<Option<Instant>>,
}

impl PushClient {
    pub fn new(
        client_key: String,
        subscription: ClientSubscription,
    ) -> (Self, mpsc::Receiver<PushMessage>) {
        let (sender, receiver) = mpsc::channel(PUSH_CHANNEL_CAPACITY);
        let client = Self {
            id: generate_client_id(),
            client_key,
            sender,
            traffic_bootstrap_subscription: Mutex::new(
                subscription.need_traffic.then(|| subscription.clone()),
            ),
            subscription: RwLock::new(subscription),
            traffic_statistics_last_sent: Mutex::new(None),
            metrics_last_sent: Mutex::new(None),
        };
        (client, receiver)
    }

    pub fn send(&self, msg: PushMessage) -> bool {
        self.sender.try_send(msg).is_ok()
    }

    pub fn update_subscription(&self, subscription: ClientSubscription) {
        let mut current = self.subscription.write();
        let mut next = subscription;
        if !next.need_traffic {
            *self.traffic_bootstrap_subscription.lock() = None;
        } else if !current.need_traffic {
            // Bootstrap must use the browser's consumed cursor even if an old
            // sender advances the shared send cursor after this update.
            *self.traffic_bootstrap_subscription.lock() = Some(next.clone());
        }
        if current.need_traffic && next.need_traffic {
            next.last_sequence = match (current.last_sequence, next.last_sequence) {
                (Some(current), Some(incoming)) => Some(current.max(incoming)),
                (Some(current), None) => Some(current),
                (None, incoming) => incoming,
            };
        }
        // Sent frames may arrive after an off-page client removes its handlers.
        // On resubscription, replay from the browser's consumed cursor instead
        // of retaining the server's larger send cursor, including late sends.
        *current = next;
    }

    pub fn get_subscription(&self) -> ClientSubscription {
        self.subscription.read().clone()
    }

    fn take_traffic_bootstrap_subscription(&self) -> ClientSubscription {
        // Keep the same lock order as update_subscription. The captured replay
        // snapshot is independent of cursor/pending updates from late senders.
        let current = self.subscription.read();
        self.traffic_bootstrap_subscription
            .lock()
            .take()
            .unwrap_or_else(|| current.clone())
    }

    #[doc(hidden)]
    pub fn reserve_traffic_statistics_push(&self, now: Instant) -> bool {
        let mut last_sent = self.traffic_statistics_last_sent.lock();
        if last_sent.is_some_and(|last| {
            now.saturating_duration_since(last)
                < Duration::from_millis(TRAFFIC_STATISTICS_PUSH_INTERVAL_MS)
        }) {
            return false;
        }
        *last_sent = Some(now);
        true
    }

    #[doc(hidden)]
    pub fn reserve_metrics_push(&self, now: Instant, interval_ms: u64) -> bool {
        let interval_ms = interval_ms.clamp(METRICS_INTERVAL_MIN_MS, METRICS_INTERVAL_MAX_MS);
        let mut last_sent = self.metrics_last_sent.lock();
        if last_sent.is_some_and(|last| {
            now.saturating_duration_since(last) < Duration::from_millis(interval_ms)
        }) {
            return false;
        }
        *last_sent = Some(now);
        true
    }
}

#[async_trait::async_trait]
pub trait PushDataProvider: Send + Sync {
    fn traffic_db_store(&self) -> Option<crate::traffic_db::SharedTrafficDbStore>;
    fn metrics_collector(&self) -> crate::metrics::SharedMetricsCollector;
    fn start_time(&self) -> u64;
    fn port(&self) -> u16;
    fn reconcile_socket_summary(&self, summary: &mut TrafficSummaryCompact);

    async fn rules_counts(&self) -> (usize, usize) {
        (0, 0)
    }

    async fn pending_authorizations_count(&self) -> usize {
        0
    }

    fn pending_ip_tls_count(&self) -> usize {
        0
    }

    fn untrusted_clients_count(&self) -> usize {
        0
    }

    fn unread_notifications_count(&self) -> i64 {
        0
    }

    fn values_data(&self) -> Option<ValuesData> {
        None
    }

    async fn scripts_data(&self) -> Option<ScriptsData> {
        None
    }

    fn replay_saved_requests_data(&self) -> Option<ReplaySavedRequestsData> {
        None
    }

    fn replay_groups_data(&self) -> Option<ReplayGroupsData> {
        None
    }

    async fn settings_scope_data(&self, _scope: &str) -> Option<serde_json::Value> {
        None
    }

    fn start_extra_push_tasks(
        &self,
        _manager: SharedPushManager,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        Vec::new()
    }
}

/// Minimal standalone `PushDataProvider` backed only by traffic stores and metrics.
pub struct TrafficPushProvider {
    pub traffic_db_store: Option<crate::traffic_db::SharedTrafficDbStore>,
    pub metrics_collector: crate::metrics::SharedMetricsCollector,
    pub start_time: u64,
    pub port: u16,
}

impl TrafficPushProvider {
    pub fn new(
        port: u16,
        traffic_db_store: Option<crate::traffic_db::SharedTrafficDbStore>,
        metrics_collector: crate::metrics::SharedMetricsCollector,
    ) -> Self {
        Self {
            traffic_db_store,
            metrics_collector,
            start_time: chrono::Utc::now().timestamp() as u64,
            port,
        }
    }
}

#[async_trait::async_trait]
impl PushDataProvider for TrafficPushProvider {
    fn traffic_db_store(&self) -> Option<crate::traffic_db::SharedTrafficDbStore> {
        self.traffic_db_store.clone()
    }

    fn metrics_collector(&self) -> crate::metrics::SharedMetricsCollector {
        self.metrics_collector.clone()
    }

    fn start_time(&self) -> u64 {
        self.start_time
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn reconcile_socket_summary(&self, _summary: &mut TrafficSummaryCompact) {}
}

pub struct PushManager {
    #[doc(hidden)]
    pub clients: DashMap<u64, Arc<PushClient>>,
    #[doc(hidden)]
    pub buckets: DashMap<String, Vec<u64>>,
    #[doc(hidden)]
    pub bucket_order: Mutex<VecDeque<String>>,
    overview_cache: RwLock<Option<OverviewData>>,
    traffic_statistics_dirty: AtomicBool,
    provider: Arc<dyn PushDataProvider>,
}

impl PushManager {
    pub fn new(provider: Arc<dyn PushDataProvider>) -> Self {
        Self {
            clients: DashMap::new(),
            buckets: DashMap::new(),
            bucket_order: Mutex::new(VecDeque::new()),
            overview_cache: RwLock::new(None),
            traffic_statistics_dirty: AtomicBool::new(false),
            provider,
        }
    }

    pub fn register_client(
        &self,
        client_key: String,
        subscription: ClientSubscription,
    ) -> (Arc<PushClient>, mpsc::Receiver<PushMessage>) {
        let evicted = self.ensure_bucket_capacity(&client_key);
        for client_id in evicted {
            if let Some((_, client)) = self.clients.remove(&client_id) {
                let _ = client.send(PushMessage::Disconnect(DisconnectData {
                    reason: "Too many active client channels".to_string(),
                }));
            }
        }

        let (client, receiver) = PushClient::new(client_key.clone(), subscription);
        let client = Arc::new(client);
        let client_id = client.id;
        self.clients.insert(client_id, client.clone());
        self.buckets
            .entry(client_key)
            .and_modify(|v| v.push(client_id))
            .or_insert_with(|| vec![client_id]);
        debug!(client_id = client_id, "Push client registered");
        (client, receiver)
    }

    pub fn unregister_client(&self, client_id: u64) {
        if let Some((_, client)) = self.clients.remove(&client_id) {
            if let Some(mut bucket) = self.buckets.get_mut(&client.client_key) {
                bucket.retain(|id| *id != client_id);
                if bucket.is_empty() {
                    drop(bucket);
                    self.buckets.remove(&client.client_key);
                    let mut order = self.bucket_order.lock();
                    order.retain(|k| k != &client.client_key);
                }
            }
            debug!(client_id = client_id, "Push client unregistered");
        }
    }

    pub fn client_count(&self) -> usize {
        self.clients.len()
    }

    pub fn has_overview_subscribers(&self) -> bool {
        self.clients
            .iter()
            .any(|client_ref| client_ref.value().get_subscription().need_overview)
    }

    pub fn has_traffic_subscribers(&self) -> bool {
        self.clients
            .iter()
            .any(|client_ref| client_ref.value().get_subscription().need_traffic)
    }

    pub fn has_metrics_subscribers(&self) -> bool {
        self.clients
            .iter()
            .any(|client_ref| client_ref.value().get_subscription().need_metrics)
    }

    pub fn invalidate_overview_cache(&self) {
        *self.overview_cache.write() = None;
    }

    fn mark_traffic_statistics_dirty(&self) {
        self.traffic_statistics_dirty.store(true, Ordering::Release);
    }

    pub fn notify_traffic_statistics_changed(&self) {
        self.mark_traffic_statistics_dirty();
    }

    #[doc(hidden)]
    pub fn take_traffic_statistics_dirty(&self) -> bool {
        self.traffic_statistics_dirty.swap(false, Ordering::AcqRel)
    }

    #[doc(hidden)]
    pub fn traffic_statistics_dirty_for_test(&self) -> bool {
        self.traffic_statistics_dirty.load(Ordering::Acquire)
    }

    #[doc(hidden)]
    pub fn send_traffic_statistics_to_client(&self, client: &Arc<PushClient>) -> bool {
        let Some(db_store) = self.provider.traffic_db_store() else {
            return true;
        };
        if !client.reserve_traffic_statistics_push(Instant::now()) {
            self.mark_traffic_statistics_dirty();
            return true;
        }
        client.send(PushMessage::TrafficStatistics(
            db_store.traffic_statistics(),
        ))
    }

    #[doc(hidden)]
    pub fn broadcast_traffic_statistics(&self) -> bool {
        let Some(db_store) = self.provider.traffic_db_store() else {
            return false;
        };
        let snapshot = db_store.traffic_statistics();
        let mut clients_to_remove = Vec::new();
        let mut deferred = false;
        let now = Instant::now();

        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.get_subscription().need_traffic {
                continue;
            }
            if !client.reserve_traffic_statistics_push(now) {
                deferred = true;
                continue;
            }
            if !client.send(PushMessage::TrafficStatistics(snapshot.clone())) {
                clients_to_remove.push(client.id);
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
        deferred
    }

    #[doc(hidden)]
    pub fn flush_dirty_traffic_statistics(&self) {
        if self.has_traffic_subscribers()
            && self.take_traffic_statistics_dirty()
            && self.broadcast_traffic_statistics()
        {
            self.mark_traffic_statistics_dirty();
        }
    }

    #[doc(hidden)]
    pub async fn build_full_overview(&self) -> OverviewData {
        let system_info = crate::metrics::SystemInfo::new(self.provider.start_time());
        let metrics = self.provider.metrics_collector().get_current();
        let traffic_count = self
            .provider
            .traffic_db_store()
            .as_ref()
            .map(|db| db.count())
            .unwrap_or(0);

        let (rules_total, rules_enabled) = self.provider.rules_counts().await;
        let pending_count = self.provider.pending_authorizations_count().await;
        let pending_ip_tls_count = self.provider.pending_ip_tls_count();
        let untrusted_clients_count = self.provider.untrusted_clients_count();
        let unread_notifications = self.provider.unread_notifications_count();
        let port = self.provider.port();

        let overview = OverviewData {
            system: serde_json::to_value(&system_info).unwrap_or_default(),
            metrics: serde_json::to_value(&metrics).unwrap_or_default(),
            rules: RulesInfo {
                total: rules_total,
                enabled: rules_enabled,
            },
            traffic: TrafficInfo {
                recorded: traffic_count,
            },
            server: ServerInfo {
                port,
                admin_url: format!("http://127.0.0.1:{}/_bifrost/", port),
            },
            pending_authorizations: pending_count,
            pending_ip_tls: pending_ip_tls_count,
            untrusted_clients: untrusted_clients_count,
            unread_notifications,
        };

        *self.overview_cache.write() = Some(overview.clone());
        overview
    }

    #[doc(hidden)]
    pub async fn build_lightweight_overview(&self) -> OverviewData {
        let cached = { self.overview_cache.read().clone() };
        let mut overview = if let Some(cached) = cached {
            cached
        } else {
            return self.build_full_overview().await;
        };

        overview.system =
            serde_json::to_value(crate::metrics::SystemInfo::new(self.provider.start_time()))
                .unwrap_or_default();
        overview.metrics = serde_json::to_value(self.provider.metrics_collector().get_current())
            .unwrap_or_default();
        overview.traffic.recorded = self
            .provider
            .traffic_db_store()
            .as_ref()
            .map(|db| db.count())
            .unwrap_or(0);
        overview
    }

    #[doc(hidden)]
    pub fn build_metrics_data(&self) -> MetricsData {
        let metrics = self.provider.metrics_collector().get_current();
        MetricsData {
            metrics: serde_json::to_value(&metrics).unwrap_or_default(),
            recorded_traffic: self
                .provider
                .traffic_db_store()
                .as_ref()
                .map(|db| db.count())
                .unwrap_or(0),
        }
    }

    #[doc(hidden)]
    pub fn ensure_bucket_capacity(&self, client_key: &str) -> Vec<u64> {
        let mut evicted_client_ids = Vec::new();
        let mut order = self.bucket_order.lock();

        if let Some(pos) = order.iter().position(|k| k == client_key) {
            let k = order.remove(pos).unwrap_or_else(|| client_key.to_string());
            order.push_back(k);
        } else {
            order.push_back(client_key.to_string());
        }

        while order.len() > MAX_CLIENT_CHANNELS {
            let Some(evicted_key) = order.pop_front() else {
                break;
            };
            if let Some((_, client_ids)) = self.buckets.remove(&evicted_key) {
                evicted_client_ids.extend(client_ids);
            }
        }

        evicted_client_ids
    }

    fn enrich_compact_summary(&self, mut summary: TrafficSummaryCompact) -> TrafficSummaryCompact {
        self.provider.reconcile_socket_summary(&mut summary);
        summary
    }

    #[doc(hidden)]
    pub fn update_pending_ids(
        &self,
        pending_ids: &[String],
        new_records: &[TrafficSummaryCompact],
        updated_records: &[TrafficSummaryCompact],
    ) -> Vec<String> {
        let mut next_pending_ids: HashSet<String> = pending_ids.iter().cloned().collect();

        for record in updated_records {
            if is_pending_traffic_record(record) {
                next_pending_ids.insert(record.id.clone());
            } else {
                next_pending_ids.remove(&record.id);
            }
        }

        for record in new_records {
            if is_pending_traffic_record(record) {
                next_pending_ids.insert(record.id.clone());
            } else {
                next_pending_ids.remove(&record.id);
            }
        }

        next_pending_ids.into_iter().collect()
    }

    #[doc(hidden)]
    pub fn send_traffic_delta_to_client(
        &self,
        client: &Arc<PushClient>,
        inserts: Vec<TrafficSummaryCompact>,
        updates: Vec<TrafficSummaryCompact>,
        metadata: TrafficDeltaMetadata,
    ) -> bool {
        let inserts = dedupe_compact_records_keep_latest(inserts);
        let updates = dedupe_compact_records_keep_latest(updates);

        if inserts.is_empty() && updates.is_empty() && metadata.oldest_sequence.is_none() {
            return true;
        }

        let last_seq = inserts.last().map(|r| r.seq);
        // Serialize queueing with cursor/pending changes so a competing sender
        // cannot overwrite pending IDs computed from an obsolete subscription.
        let mut sub = client.subscription.write();
        let next_pending_ids = self.update_pending_ids(&sub.pending_ids, &inserts, &updates);

        let msg = PushMessage::TrafficDelta(TrafficDeltaData {
            inserts,
            updates,
            has_more: metadata.has_more,
            server_total: metadata.server_total,
            server_sequence: metadata.server_sequence,
            database_epoch: self
                .provider
                .traffic_db_store()
                .as_ref()
                .map(|store| store.database_epoch().to_string()),
            oldest_sequence: metadata.oldest_sequence,
        });

        if !client.send(msg) {
            return false;
        }

        if let Some(seq) = last_seq {
            sub.last_sequence = Some(sub.last_sequence.map_or(seq, |current| current.max(seq)));
        }
        sub.pending_ids = next_pending_ids;
        true
    }

    pub async fn broadcast_traffic_events(
        &self,
        inserts: Vec<TrafficSummaryCompact>,
        updates: Vec<TrafficSummaryCompact>,
        server_total: usize,
        server_sequence: u64,
        oldest_sequence: Option<u64>,
    ) {
        if inserts.is_empty() && updates.is_empty() {
            return;
        }

        let mut clients_to_remove = Vec::new();

        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            let subscription = client.get_subscription();
            if !subscription.need_traffic {
                continue;
            }

            let filtered_inserts: Vec<_> = inserts
                .iter()
                .filter(|record| {
                    subscription
                        .last_sequence
                        .is_none_or(|last_sequence| record.seq > last_sequence)
                })
                .cloned()
                .collect();

            if !self.send_traffic_delta_to_client(
                client,
                filtered_inserts,
                updates.clone(),
                TrafficDeltaMetadata {
                    has_more: false,
                    server_total,
                    server_sequence,
                    oldest_sequence,
                },
            ) {
                clients_to_remove.push(client.id);
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn broadcast_traffic_updates(&self) {
        let Some(db_store) = self.provider.traffic_db_store() else {
            return;
        };
        self.broadcast_traffic_delta(&db_store).await;
    }

    async fn broadcast_traffic_delta(&self, db_store: &crate::traffic_db::SharedTrafficDbStore) {
        let mut clients_to_remove = Vec::new();
        let current_sequence = db_store.current_sequence();
        let oldest_sequence = db_store.oldest_sequence();

        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            let subscription = client.get_subscription();
            if !subscription.need_traffic {
                continue;
            }

            let last_known_sequence = subscription.last_sequence.unwrap_or(0);
            let has_new_records = current_sequence > last_known_sequence.saturating_add(1);
            if !has_new_records && subscription.pending_ids.is_empty() {
                continue;
            }

            let result = if let Some(cursor) = subscription.last_sequence {
                let query_params = QueryParams {
                    cursor: Some(cursor),
                    limit: Some(500),
                    direction: Direction::Forward,
                    ..Default::default()
                };
                db_store.query(&query_params)
            } else {
                db_store.query_latest_window(500)
            };
            let new_records: Vec<_> = result
                .records
                .into_iter()
                .map(|s| self.enrich_compact_summary(s))
                .collect();

            let updated_records: Vec<TrafficSummaryCompact> =
                if !subscription.pending_ids.is_empty() {
                    let ids: Vec<&str> = subscription
                        .pending_ids
                        .iter()
                        .map(|s| s.as_str())
                        .collect();
                    db_store
                        .get_by_ids(&ids)
                        .into_iter()
                        .map(|s| self.enrich_compact_summary(s))
                        .collect()
                } else {
                    Vec::new()
                };

            if !self.send_traffic_delta_to_client(
                client,
                new_records,
                updated_records,
                TrafficDeltaMetadata {
                    has_more: result.has_more,
                    server_total: result.total,
                    server_sequence: result.server_sequence,
                    oldest_sequence,
                },
            ) {
                clients_to_remove.push(client.id);
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    fn send_initial_traffic_delta(
        &self,
        client: &Arc<PushClient>,
        db_store: &crate::traffic_db::SharedTrafficDbStore,
        subscription: &ClientSubscription,
    ) {
        if !subscription.need_traffic {
            return;
        }

        let result = if let Some(cursor) = subscription.last_sequence {
            // A sleeping page can reconnect thousands of records behind. Send
            // only the newest bounded UI window, split into small messages, so
            // recovery reaches the current tail without one giant allocation.
            let mut result = db_store.query_latest_window(TRAFFIC_RECONNECT_WINDOW_LIMIT);
            result.records.retain(|record| record.seq > cursor);
            result
        } else {
            db_store.query_latest_window(TRAFFIC_DELTA_BATCH_LIMIT)
        };
        let new_records: Vec<_> = result
            .records
            .into_iter()
            .map(|s| self.enrich_compact_summary(s))
            .collect();

        let updated_records: Vec<TrafficSummaryCompact> = if !subscription.pending_ids.is_empty() {
            let ids: Vec<&str> = subscription
                .pending_ids
                .iter()
                .map(|s| s.as_str())
                .collect();
            db_store
                .get_by_ids(&ids)
                .into_iter()
                .map(|s| self.enrich_compact_summary(s))
                .collect()
        } else {
            Vec::new()
        };
        let oldest_sequence = db_store.oldest_sequence();

        if new_records.is_empty() {
            let _ = self.send_traffic_delta_to_client(
                client,
                Vec::new(),
                updated_records,
                TrafficDeltaMetadata {
                    has_more: result.has_more,
                    server_total: result.total,
                    server_sequence: result.server_sequence,
                    oldest_sequence,
                },
            );
            return;
        }

        let chunk_count = new_records.len().div_ceil(TRAFFIC_DELTA_BATCH_LIMIT);
        for (index, chunk) in new_records.chunks(TRAFFIC_DELTA_BATCH_LIMIT).enumerate() {
            let updates = if index == 0 {
                updated_records.clone()
            } else {
                Vec::new()
            };
            let has_more = result.has_more || index + 1 < chunk_count;
            if !self.send_traffic_delta_to_client(
                client,
                chunk.to_vec(),
                updates,
                TrafficDeltaMetadata {
                    has_more,
                    server_total: result.total,
                    server_sequence: result.server_sequence,
                    oldest_sequence,
                },
            ) {
                break;
            }
        }
    }

    pub fn send_initial_traffic(&self, client: &Arc<PushClient>) {
        let subscription = client.take_traffic_bootstrap_subscription();
        if !subscription.need_traffic {
            return;
        }

        if let Some(db_store) = self.provider.traffic_db_store() {
            self.send_initial_traffic_delta(client, &db_store, &subscription);
            self.send_traffic_statistics_to_client(client);
        }
    }

    pub async fn broadcast_overview(&self) {
        let mut clients_to_remove = Vec::new();
        let overview = self.build_full_overview().await;

        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            let subscription = client.get_subscription();

            if subscription.need_overview {
                let msg = PushMessage::OverviewUpdate(overview.clone());
                if !client.send(msg) {
                    clients_to_remove.push(client.id);
                }
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn broadcast_overview_lightweight(&self) {
        let mut clients_to_remove = Vec::new();
        let overview = self.build_lightweight_overview().await;

        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            let subscription = client.get_subscription();

            if subscription.need_overview {
                let msg = PushMessage::OverviewUpdate(overview.clone());
                if !client.send(msg) {
                    clients_to_remove.push(client.id);
                }
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn broadcast_metrics(&self) {
        self.broadcast_metrics_with_interval(0).await;
    }

    pub async fn broadcast_metrics_with_interval(&self, _elapsed_ms: u64) {
        let mut clients_to_remove = Vec::new();
        let now = Instant::now();
        let clients: Vec<_> = self
            .clients
            .iter()
            .filter_map(|client_ref| {
                let client = client_ref.value();
                let subscription = client.get_subscription();

                if !subscription.need_metrics {
                    return None;
                }

                client
                    .reserve_metrics_push(now, subscription.metrics_interval_ms)
                    .then(|| client.clone())
            })
            .collect();

        if clients.is_empty() {
            return;
        }

        let metrics_data = self.build_metrics_data();

        for client in clients {
            let subscription = client.get_subscription();
            if subscription.need_metrics
                && !client.send(PushMessage::MetricsUpdate(metrics_data.clone()))
            {
                clients_to_remove.push(client.id);
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn broadcast_history(&self) {
        let mut clients_to_remove = Vec::new();

        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            let subscription = client.get_subscription();

            if subscription.need_history {
                let history = self
                    .provider
                    .metrics_collector()
                    .get_history(Some(subscription.history_limit));
                let history_json: Vec<serde_json::Value> = history
                    .into_iter()
                    .map(|m| serde_json::to_value(&m).unwrap_or_default())
                    .collect();

                let msg = PushMessage::HistoryUpdate(HistoryData {
                    history: history_json,
                });

                if !client.send(msg) {
                    clients_to_remove.push(client.id);
                }
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    #[doc(hidden)]
    pub fn has_settings_scope(subscription: &ClientSubscription, scope: &str) -> bool {
        subscription
            .settings_scopes
            .iter()
            .any(|item| item == scope)
    }

    #[doc(hidden)]
    pub fn has_settings_scope_subscribers(&self, scope: &str) -> bool {
        self.clients.iter().any(|client_ref| {
            Self::has_settings_scope(&client_ref.value().get_subscription(), scope)
        })
    }

    #[doc(hidden)]
    pub fn build_values_data(&self) -> Option<ValuesData> {
        self.provider.values_data()
    }

    #[doc(hidden)]
    pub async fn build_scripts_data(&self) -> Option<ScriptsData> {
        self.provider.scripts_data().await
    }

    #[doc(hidden)]
    pub fn build_replay_saved_requests_data(&self) -> Option<ReplaySavedRequestsData> {
        self.provider.replay_saved_requests_data()
    }

    #[doc(hidden)]
    pub fn build_replay_groups_data(&self) -> Option<ReplayGroupsData> {
        self.provider.replay_groups_data()
    }

    #[doc(hidden)]
    pub async fn build_settings_update(&self, scope: &str) -> Option<SettingsUpdateData> {
        let data = self.provider.settings_scope_data(scope).await?;
        Some(SettingsUpdateData {
            scope: scope.to_string(),
            data,
        })
    }

    pub async fn broadcast_values_snapshot(&self) {
        let Some(values_data) = self.build_values_data() else {
            return;
        };
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if client.get_subscription().need_values
                && !client.send(PushMessage::ValuesUpdate(values_data.clone()))
            {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub fn send_values_snapshot_to_client(&self, client: &Arc<PushClient>) {
        if !client.get_subscription().need_values {
            return;
        }
        if let Some(values_data) = self.build_values_data() {
            client.send(PushMessage::ValuesUpdate(values_data));
        }
    }

    pub async fn broadcast_scripts_snapshot(&self) {
        let Some(scripts_data) = self.build_scripts_data().await else {
            return;
        };
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if client.get_subscription().need_scripts
                && !client.send(PushMessage::ScriptsUpdate(scripts_data.clone()))
            {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn send_scripts_snapshot_to_client(&self, client: &Arc<PushClient>) {
        if !client.get_subscription().need_scripts {
            return;
        }
        if let Some(scripts_data) = self.build_scripts_data().await {
            client.send(PushMessage::ScriptsUpdate(scripts_data));
        }
    }

    pub async fn broadcast_replay_saved_requests_snapshot(&self) {
        let Some(data) = self.build_replay_saved_requests_data() else {
            return;
        };
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if client.get_subscription().need_replay_saved_requests
                && !client.send(PushMessage::ReplaySavedRequestsUpdate(data.clone()))
            {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn broadcast_replay_groups_snapshot(&self) {
        let Some(data) = self.build_replay_groups_data() else {
            return;
        };
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if client.get_subscription().need_replay_groups
                && !client.send(PushMessage::ReplayGroupsUpdate(data.clone()))
            {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn broadcast_settings_scope(&self, scope: &str) {
        let Some(data) = self.build_settings_update(scope).await else {
            return;
        };
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if Self::has_settings_scope(&client.get_subscription(), scope)
                && !client.send(PushMessage::SettingsUpdate(data.clone()))
            {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn broadcast_notification(&self, data: NotificationPushData) {
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.send(PushMessage::Notification(data.clone())) {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub async fn send_settings_scope_to_client(&self, client: &Arc<PushClient>, scope: &str) {
        let Some(data) = self.build_settings_update(scope).await else {
            return;
        };
        if Self::has_settings_scope(&client.get_subscription(), scope) {
            client.send(PushMessage::SettingsUpdate(data));
        }
    }

    pub async fn send_initial_data(&self, client: &Arc<PushClient>) {
        let subscription = client.get_subscription();

        if subscription.need_traffic {
            if let Some(db_store) = self.provider.traffic_db_store() {
                let traffic_subscription = client.take_traffic_bootstrap_subscription();
                self.send_initial_traffic_delta(client, &db_store, &traffic_subscription);
                self.send_traffic_statistics_to_client(client);
            }
        }

        if subscription.need_overview {
            client.send(PushMessage::OverviewUpdate(
                self.build_full_overview().await,
            ));
        }

        if subscription.need_history {
            let history = self
                .provider
                .metrics_collector()
                .get_history(Some(subscription.history_limit));
            let history_json: Vec<serde_json::Value> = history
                .into_iter()
                .map(|m| serde_json::to_value(&m).unwrap_or_default())
                .collect();

            client.send(PushMessage::HistoryUpdate(HistoryData {
                history: history_json,
            }));
        }

        if subscription.need_metrics
            && client.reserve_metrics_push(Instant::now(), subscription.metrics_interval_ms)
        {
            client.send(PushMessage::MetricsUpdate(self.build_metrics_data()));
        }

        if subscription.need_values {
            self.send_values_snapshot_to_client(client);
        }

        if subscription.need_scripts {
            self.send_scripts_snapshot_to_client(client).await;
        }

        if subscription.need_replay_saved_requests {
            if let Some(data) = self.build_replay_saved_requests_data() {
                client.send(PushMessage::ReplaySavedRequestsUpdate(data));
            }
        }

        if subscription.need_replay_groups {
            if let Some(data) = self.build_replay_groups_data() {
                client.send(PushMessage::ReplayGroupsUpdate(data));
            }
        }

        for scope in &subscription.settings_scopes {
            if let Some(data) = self.build_settings_update(scope).await {
                client.send(PushMessage::SettingsUpdate(data));
            }
        }
    }

    pub fn broadcast_plugins_changed(&self) {
        for client in self.clients.iter() {
            client.value().send(PushMessage::PluginsChanged);
        }
    }
    pub fn broadcast_replay_request_updated(
        &self,
        action: &str,
        request_id: Option<&str>,
        group_id: Option<&str>,
    ) {
        let msg = PushMessage::ReplayRequestUpdated(ReplayRequestUpdatedData {
            action: action.to_string(),
            request_id: request_id.map(|s| s.to_string()),
            group_id: group_id.map(|s| s.to_string()),
        });

        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.send(msg.clone()) {
                clients_to_remove.push(client.id);
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub fn broadcast_traffic_deleted(&self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        self.mark_traffic_statistics_dirty();
        let msg = PushMessage::TrafficDeleted(TrafficDeletedData { ids });
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.send(msg.clone()) {
                clients_to_remove.push(client.id);
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub fn broadcast_replay_history_updated(
        &self,
        action: &str,
        request_id: Option<&str>,
        history_id: Option<&str>,
    ) {
        let msg = PushMessage::ReplayHistoryUpdated(ReplayHistoryUpdatedData {
            action: action.to_string(),
            request_id: request_id.map(|s| s.to_string()),
            history_id: history_id.map(|s| s.to_string()),
        });

        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.send(msg.clone()) {
                clients_to_remove.push(client.id);
            }
        }

        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub fn broadcast_breakpoint_paused(&self, data: BreakpointPausedPushData) {
        let msg = PushMessage::BreakpointPaused(data);
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.send(msg.clone()) {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub fn broadcast_breakpoint_settings_updated(&self, data: BreakpointSettingsPushData) {
        let msg = PushMessage::BreakpointSettingsUpdated(data);
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.send(msg.clone()) {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }

    pub fn broadcast_breakpoint_resumed(&self, request_id: String, phase: String, reason: String) {
        let msg = PushMessage::BreakpointResumed(BreakpointResumedPushData {
            request_id,
            phase,
            reason,
        });
        let mut clients_to_remove = Vec::new();
        for client_ref in self.clients.iter() {
            let client = client_ref.value();
            if !client.send(msg.clone()) {
                clients_to_remove.push(client.id);
            }
        }
        for client_id in clients_to_remove {
            self.unregister_client(client_id);
        }
    }
    /// Wait for a single new traffic record matching `matcher` (capture-wait).
    ///
    /// Subscribes to the traffic store event broadcast and resolves on the
    /// first incoming `TrafficStoreEvent::Inserted` whose compact summary
    /// passes `matcher`. Returns `CaptureWaitOutcome::matched = None` if no
    /// matching record arrives within `timeout`.
    ///
    /// This is an additive API and does not interact with the existing
    /// push-broadcast loop. Multiple concurrent `subscribe_once` calls are
    /// supported because `traffic_db_store.subscribe()` is a multi-consumer
    /// broadcast channel.
    pub async fn subscribe_once<F>(&self, matcher: F, timeout: Duration) -> CaptureWaitOutcome
    where
        F: Fn(&TrafficSummaryCompact) -> bool + Send + Sync + 'static,
    {
        let Some(db_store) = self.provider.traffic_db_store() else {
            return CaptureWaitOutcome {
                matched: None,
                scanned: 0,
            };
        };

        let scanned = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let scanned_for_task = scanned.clone();
        let (tx, rx) = tokio::sync::oneshot::channel::<TrafficSummaryCompact>();

        let task = tokio::spawn(async move {
            let mut receiver = db_store.subscribe();
            let mut tx = Some(tx);
            loop {
                match receiver.recv().await {
                    Ok(TrafficStoreEvent::Inserted(record)) => {
                        let compact = TrafficSummaryCompact::from_record(&record);
                        scanned_for_task.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if matcher(&compact) {
                            if let Some(sender) = tx.take() {
                                let _ = sender.send(compact);
                            }
                            return;
                        }
                    }
                    Ok(TrafficStoreEvent::Updated(_)) => {
                        // capture-wait only fires on freshly inserted records
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });

        let outcome = match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(record)) => CaptureWaitOutcome {
                matched: Some(record),
                scanned: scanned.load(std::sync::atomic::Ordering::Relaxed),
            },
            Ok(Err(_)) | Err(_) => CaptureWaitOutcome {
                matched: None,
                scanned: scanned.load(std::sync::atomic::Ordering::Relaxed),
            },
        };

        task.abort();
        outcome
    }
}

#[derive(Debug, Clone)]
pub struct CaptureWaitOutcome {
    pub matched: Option<TrafficSummaryCompact>,
    pub scanned: usize,
}

pub type SharedPushManager = Arc<PushManager>;

pub fn start_push_tasks(manager: SharedPushManager) -> Vec<tokio::task::JoinHandle<()>> {
    let mut handles = Vec::new();

    if let Some(db_store) = manager.provider.traffic_db_store() {
        let weak_manager = Arc::downgrade(&manager);
        db_store.set_cleanup_notifier(Arc::new(move |ids| {
            if let Some(manager) = weak_manager.upgrade() {
                manager.broadcast_traffic_deleted(ids.to_vec());
            }
        }));

        let manager_traffic = manager.clone();
        handles.push(tokio::spawn(async move {
            let mut receiver = db_store.subscribe();
            loop {
                let first_event = match receiver.recv().await {
                    Ok(event) => event,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        manager_traffic.mark_traffic_statistics_dirty();
                        if manager_traffic.has_traffic_subscribers() {
                            manager_traffic.broadcast_traffic_updates().await;
                        }
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };

                let mut inserts = Vec::with_capacity(32);
                let mut updates = Vec::with_capacity(32);

                let mut push_event =
                    |event| match event {
                        TrafficStoreEvent::Inserted(record) => {
                            inserts.push(manager_traffic.enrich_compact_summary(
                                TrafficSummaryCompact::from_record(&record),
                            ));
                        }
                        TrafficStoreEvent::Updated(record) => {
                            updates.push(manager_traffic.enrich_compact_summary(
                                TrafficSummaryCompact::from_record(&record),
                            ));
                        }
                    };

                push_event(first_event);
                manager_traffic.mark_traffic_statistics_dirty();

                for _ in 1..TRAFFIC_DELTA_BATCH_LIMIT {
                    match receiver.try_recv() {
                        Ok(event) => push_event(event),
                        Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
                        Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                            inserts.clear();
                            updates.clear();
                            break;
                        }
                        Err(tokio::sync::broadcast::error::TryRecvError::Closed) => return,
                    }
                }

                if inserts.is_empty() && updates.is_empty() {
                    if manager_traffic.has_traffic_subscribers() {
                        manager_traffic.broadcast_traffic_updates().await;
                    }
                    continue;
                }

                if manager_traffic.has_traffic_subscribers() {
                    manager_traffic
                        .broadcast_traffic_events(
                            inserts,
                            updates,
                            db_store.count(),
                            db_store.current_sequence(),
                            db_store.oldest_sequence(),
                        )
                        .await;
                }
            }
        }));

        let manager_pending = manager.clone();
        handles.push(tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(Duration::from_millis(TRAFFIC_PENDING_REFRESH_INTERVAL_MS));
            loop {
                interval.tick().await;
                if manager_pending.has_traffic_subscribers() {
                    manager_pending.broadcast_traffic_updates().await;
                }
            }
        }));

        let manager_statistics = manager.clone();
        handles.push(tokio::spawn(async move {
            let period = Duration::from_millis(TRAFFIC_STATISTICS_PUSH_INTERVAL_MS);
            let start = tokio::time::Instant::now() + period;
            let mut interval = tokio::time::interval_at(start, period);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                manager_statistics.flush_dirty_traffic_statistics();
            }
        }));
    }

    let manager_overview = manager.clone();
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            interval.tick().await;
            if manager_overview.has_overview_subscribers() {
                manager_overview.broadcast_overview_lightweight().await;
            }
        }
    }));

    let manager_metrics = manager.clone();
    handles.push(tokio::spawn(async move {
        let base_interval_ms: u64 = 500;
        let mut interval = tokio::time::interval(Duration::from_millis(base_interval_ms));
        let mut tick_count: u64 = 0;
        loop {
            interval.tick().await;
            tick_count = tick_count.wrapping_add(1);
            if manager_metrics.has_metrics_subscribers() {
                let elapsed_ms = tick_count * base_interval_ms;
                manager_metrics
                    .broadcast_metrics_with_interval(elapsed_ms)
                    .await;
            }
        }
    }));

    let manager_history = manager.clone();
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            interval.tick().await;
            if manager_history.client_count() > 0 {
                manager_history.broadcast_history().await;
            }
        }
    }));

    let manager_mobile_devices = manager.clone();
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            if manager_mobile_devices.has_settings_scope_subscribers(SETTINGS_SCOPE_MOBILE_DEVICES)
            {
                manager_mobile_devices
                    .broadcast_settings_scope(SETTINGS_SCOPE_MOBILE_DEVICES)
                    .await;
            }
        }
    }));

    handles.extend(manager.provider.start_extra_push_tasks(manager.clone()));

    handles
}

#[cfg(test)]
mod standalone_tests {
    use super::*;
    use crate::metrics::MetricsCollector;

    #[tokio::test]
    async fn traffic_push_provider_defaults_and_manager_lifecycle() {
        let collector = Arc::new(MetricsCollector::default());
        let provider = Arc::new(TrafficPushProvider::new(19999, None, collector.clone()));
        assert_eq!(provider.port(), 19999);
        assert!(provider.traffic_db_store().is_none());
        assert_eq!(provider.rules_counts().await, (0, 0));
        assert_eq!(provider.pending_authorizations_count().await, 0);
        assert_eq!(provider.pending_ip_tls_count(), 0);
        assert_eq!(provider.untrusted_clients_count(), 0);
        assert_eq!(provider.unread_notifications_count(), 0);
        assert!(provider.values_data().is_none());
        assert!(provider.scripts_data().await.is_none());
        assert!(provider.replay_saved_requests_data().is_none());
        assert!(provider.replay_groups_data().is_none());
        assert!(provider
            .settings_scope_data(SETTINGS_SCOPE_TLS_CONFIG)
            .await
            .is_none());

        let manager = Arc::new(PushManager::new(provider));
        let (client, mut rx) = manager.register_client(
            "standalone".to_string(),
            ClientSubscription {
                need_metrics: true,
                ..Default::default()
            },
        );
        assert_eq!(manager.client_count(), 1);
        manager.send_initial_data(&client).await;
        let _ = rx.try_recv();
        manager.unregister_client(client.id);
        assert_eq!(manager.client_count(), 0);
    }
}
