//! Decoupled runtime state for `bifrost-proxy`.
//!
//! Replaces direct coupling to `bifrost-admin::AdminState` by composing only
//! the domain crates (`bifrost-traffic`, `bifrost-policy`, `bifrost-vpn-control`,
//! `bifrost-core`, `bifrost-storage`, `bifrost-script`) plus an optional
//! `bifrost_traffic::AdminRequestHandler` bridge implemented by `bifrost-admin`.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use bifrost_core::{
    ClientAccessControl, ProcessResolverDiagnostics, ProxyCertificate, SharedTemporaryPortManager,
};
use bifrost_policy::{Center as PolicyCenter, SharedClientTrustTracker, SharedIpTlsPendingManager};
use bifrost_script::{ScriptManager, SharedScriptManager};
use bifrost_storage::{
    ConfigManager, RuntimeConfig, SharedConfigManager, SharedRuntimeConfig, ValuesStorage,
};
use bifrost_traffic::{
    AdminBoxBody, AdminRequestHandler, BreakpointManager, BrowserDebugBroker, ConnectionMonitor,
    ConnectionRegistry, MetricsCollector, PushDataProvider, SharedAsyncTrafficWriter,
    SharedBodyStore, SharedBreakpointManager, SharedBrowserDebugBroker, SharedConnectionMonitor,
    SharedConnectionRegistry, SharedFrameStore, SharedMetricsCollector, SharedPushManager,
    SharedTrafficDbStore, SharedWsPayloadStore, SseHub, TrafficDbStore, TrafficPushProvider,
    TrafficRecord,
};
use bifrost_vpn_control::{
    quic_metrics::QuicMetricsRegistry, Control as VpnControl, Listeners as VpnListeners,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, Request, Response, StatusCode};
use parking_lot::RwLock as ParkingRwLock;
use tokio::sync::RwLock;

pub type SharedAccessControl = Arc<RwLock<ClientAccessControl>>;
pub type SharedValuesStorage = Arc<ParkingRwLock<ValuesStorage>>;
pub type SharedProxyRuntime = Arc<ProxyRuntime>;

const DEFAULT_MAX_BODY_BUFFER_SIZE: usize = 10 * 1024 * 1024;
const DEFAULT_MAX_BODY_PROBE_SIZE: usize = 64 * 1024;

pub struct ProxyRuntime {
    pub usage: Arc<bifrost_traffic::usage::Usage>,
    pub traffic_db_store: Option<SharedTrafficDbStore>,
    pub async_traffic_writer: Option<SharedAsyncTrafficWriter>,
    pub metrics_collector: SharedMetricsCollector,
    pub process_resolver_diagnostics: Arc<ParkingRwLock<Option<Arc<ProcessResolverDiagnostics>>>>,
    pub values_storage: Option<SharedValuesStorage>,
    pub access_control: Option<SharedAccessControl>,
    pub body_store: Option<SharedBodyStore>,
    pub frame_store: Option<SharedFrameStore>,
    pub ws_payload_store: Option<SharedWsPayloadStore>,
    pub start_time: u64,
    pub port: Arc<AtomicU16>,
    pub policies: Arc<PolicyCenter>,
    pub vpn_listeners: Arc<VpnListeners>,
    pub quic_metrics: Arc<QuicMetricsRegistry>,
    pub vpn: Arc<OnceLock<VpnControl>>,
    pub proxy_certificates: Arc<ParkingRwLock<Vec<ProxyCertificate>>>,
    pub connection_monitor: SharedConnectionMonitor,
    pub sse_hub: Arc<SseHub>,
    pub runtime_config: SharedRuntimeConfig,
    pub connection_registry: SharedConnectionRegistry,
    pub config_manager: Option<SharedConfigManager>,
    pub max_body_buffer_size: Arc<AtomicUsize>,
    pub max_body_probe_size: Arc<AtomicUsize>,
    pub super_performance_mode: Arc<AtomicBool>,
    pub binary_traffic_performance_mode: Arc<AtomicBool>,
    pub script_manager: Option<SharedScriptManager>,
    pub ip_tls_pending_manager: Option<SharedIpTlsPendingManager>,
    pub client_trust_tracker: Option<SharedClientTrustTracker>,
    pub devtools_broker: SharedBrowserDebugBroker,
    pub breakpoint_manager: SharedBreakpointManager,
    pub temporary_port_manager: Arc<ParkingRwLock<Option<SharedTemporaryPortManager>>>,
    pub admin_handler: Option<Arc<dyn AdminRequestHandler>>,
}

impl ProxyRuntime {
    pub fn new(port: u16) -> Self {
        let usage = Arc::new(bifrost_traffic::usage::Usage::default());
        Self {
            traffic_db_store: None,
            usage: usage.clone(),
            async_traffic_writer: None,
            metrics_collector: Arc::new(MetricsCollector::default().with_usage(usage)),
            process_resolver_diagnostics: Arc::new(ParkingRwLock::new(None)),
            values_storage: None,
            access_control: None,
            body_store: None,
            frame_store: None,
            ws_payload_store: None,
            start_time: chrono::Utc::now().timestamp() as u64,
            port: Arc::new(AtomicU16::new(port)),
            policies: Arc::new(PolicyCenter::default()),
            vpn_listeners: Arc::new(VpnListeners::default()),
            quic_metrics: Arc::new(QuicMetricsRegistry::new()),
            vpn: Arc::new(OnceLock::new()),
            proxy_certificates: Arc::new(ParkingRwLock::default()),
            connection_monitor: Arc::new(ConnectionMonitor::new()),
            sse_hub: SseHub::new(),
            runtime_config: Arc::new(RwLock::new(RuntimeConfig::default())),
            connection_registry: Arc::new(ConnectionRegistry::default()),
            config_manager: None,
            max_body_buffer_size: Arc::new(AtomicUsize::new(DEFAULT_MAX_BODY_BUFFER_SIZE)),
            max_body_probe_size: Arc::new(AtomicUsize::new(DEFAULT_MAX_BODY_PROBE_SIZE)),
            super_performance_mode: Arc::new(AtomicBool::new(false)),
            binary_traffic_performance_mode: Arc::new(AtomicBool::new(true)),
            script_manager: None,
            ip_tls_pending_manager: None,
            client_trust_tracker: None,
            devtools_broker: Arc::new(BrowserDebugBroker::new()),
            breakpoint_manager: Arc::new(BreakpointManager::new()),
            temporary_port_manager: Arc::new(ParkingRwLock::new(None)),
            admin_handler: None,
        }
    }

    pub fn port(&self) -> u16 {
        self.port.load(Ordering::Relaxed)
    }

    pub fn set_port(&self, port: u16) {
        self.port.store(port, Ordering::SeqCst);
    }

    pub fn set_process_resolver_diagnostics(&self, diagnostics: Arc<ProcessResolverDiagnostics>) {
        *self.process_resolver_diagnostics.write() = Some(diagnostics);
    }

    pub fn process_resolver_diagnostics(&self) -> Option<Arc<ProcessResolverDiagnostics>> {
        self.process_resolver_diagnostics.read().clone()
    }

    pub fn get_max_body_buffer_size(&self) -> usize {
        self.max_body_buffer_size.load(Ordering::Relaxed)
    }

    pub fn get_max_body_probe_size(&self) -> usize {
        self.max_body_probe_size.load(Ordering::Relaxed)
    }

    pub fn get_binary_traffic_performance_mode(&self) -> bool {
        self.binary_traffic_performance_mode.load(Ordering::Relaxed)
    }

    pub fn get_super_performance_mode(&self) -> bool {
        self.super_performance_mode.load(Ordering::Relaxed)
    }

    pub fn set_max_body_buffer_size(&self, size: usize) {
        self.max_body_buffer_size.store(size, Ordering::SeqCst);
    }

    pub fn set_max_body_probe_size(&self, size: usize) {
        self.max_body_probe_size.store(size, Ordering::SeqCst);
    }

    pub fn set_binary_traffic_performance_mode(&self, enabled: bool) {
        self.binary_traffic_performance_mode
            .store(enabled, Ordering::SeqCst);
    }

    pub fn set_super_performance_mode(&self, enabled: bool) {
        self.super_performance_mode.store(enabled, Ordering::SeqCst);
    }

    pub fn metadata_only(&self, id: &str) -> bool {
        self.get_super_performance_mode()
            || self
                .traffic_db_store
                .as_ref()
                .is_some_and(|s| s.has_metadata(id))
    }

    #[inline]
    pub fn record_traffic(&self, record: TrafficRecord) {
        self.usage.observe(&record, None);
        if self.get_super_performance_mode() {
            if let Some(store) = &self.traffic_db_store {
                store.record_metadata(record);
            }
            return;
        }
        if let Some(ref writer) = self.async_traffic_writer {
            writer.record(record);
        } else if let Some(ref db_store) = self.traffic_db_store {
            db_store.record(record);
        } else {
            tracing::error!("[PROXY_RUNTIME] No traffic_db_store configured; drop record");
        }
    }

    #[inline]
    pub fn update_traffic_by_id<F>(&self, id: &str, updater: F)
    where
        F: Fn(&mut TrafficRecord) + Send + Sync + Clone + 'static,
    {
        let usage = self.usage.clone();
        let updater = move |record: &mut TrafficRecord| {
            let before = (record.upload_bytes, record.download_bytes);
            updater(record);
            usage.observe(record, Some(before));
        };
        if self
            .traffic_db_store
            .as_ref()
            .is_some_and(|store| store.update_metadata(id, &updater))
            || self.get_super_performance_mode()
        {
            return;
        }
        if let Some(ref writer) = self.async_traffic_writer {
            writer.update_by_id(id, updater);
        } else if let Some(ref db_store) = self.traffic_db_store {
            db_store.update_by_id(id, updater);
        } else {
            tracing::error!("[PROXY_RUNTIME] No traffic_db_store configured; drop update");
        }
    }

    pub fn update_client_process(
        &self,
        id: &str,
        client_app: String,
        client_pid: u32,
        client_path: Option<String>,
    ) {
        self.update_traffic_by_id(id, move |record| {
            if record.client_app.is_none() {
                record.client_app = Some(client_app.clone());
            }
            if record.client_pid.is_none() {
                record.client_pid = Some(client_pid);
            }
            if record.client_path.is_none() {
                record.client_path = client_path.clone();
            }
        });
    }

    pub fn vpn_flow(
        &self,
        identity: bifrost_traffic::usage::Identity<'_>,
        ingress: &str,
        listener_port: u16,
        client_port: u16,
        tunnel_source: Option<SocketAddr>,
        transport: bifrost_traffic::usage::Transport,
    ) -> bifrost_traffic::usage::Meter {
        bifrost_traffic::usage::vpn::vpn_flow(
            &self.usage,
            &self.metrics_collector,
            self.traffic_db_store.as_ref(),
            self.get_super_performance_mode(),
            identity,
            ingress,
            listener_port,
            client_port,
            tunnel_source,
            transport,
        )
    }

    fn runtime_socket_status(
        &self,
        id: &str,
        is_sse: bool,
    ) -> Option<bifrost_traffic::SocketStatus> {
        if is_sse {
            return self.sse_hub.get_socket_status(id);
        }
        if let Some(status) = self.connection_monitor.get_connection_status(id) {
            return Some(status);
        }
        self.frame_store.as_ref().and_then(|fs| {
            fs.get_metadata(id)
                .map(|metadata| bifrost_traffic::SocketStatus {
                    is_open: !metadata.is_closed,
                    frame_count: metadata.frame_count as usize,
                    ..Default::default()
                })
        })
    }

    pub fn reconcile_traffic_record(&self, record: &mut TrafficRecord) {
        if record.vpn.is_some() || (!record.is_sse && !record.is_websocket && !record.is_tunnel) {
            return;
        }
        if let Some(status) = self.runtime_socket_status(&record.id, record.is_sse) {
            record.frame_count = status.frame_count;
            record.last_frame_id = status.frame_count as u64;
            record.socket_status = Some(status);
        } else if let Some(socket_status) = record.socket_status.as_mut() {
            if socket_status.is_open {
                socket_status.is_open = false;
            }
        } else {
            let status = bifrost_traffic::SocketStatus {
                is_open: false,
                frame_count: record.frame_count,
                ..Default::default()
            };
            record.last_frame_id = record.last_frame_id.max(status.frame_count as u64);
            record.socket_status = Some(status);
        }
        if let Some(ref socket_status) = record.socket_status {
            let total = socket_status.send_bytes + socket_status.receive_bytes;
            record.upload_bytes = record.upload_bytes.max(socket_status.send_bytes as usize);
            record.download_bytes = record
                .download_bytes
                .max(socket_status.receive_bytes as usize);
            if record.is_sse && total > 0 {
                record.response_size = record.response_size.max(total as usize);
            }
        }
    }

    pub fn temporary_port_manager(&self) -> Option<SharedTemporaryPortManager> {
        self.temporary_port_manager.read().clone()
    }

    pub fn set_temporary_port_manager(&self, manager: SharedTemporaryPortManager) {
        *self.temporary_port_manager.write() = Some(manager);
    }

    pub fn badge_rules_json(&self) -> String {
        if let Some(handler) = &self.admin_handler {
            handler.badge_rules_json()
        } else {
            r#"{"rules":[],"merged_content":"","share_env":{"active":false}}"#.to_string()
        }
    }

    pub fn remote_http_admin_enabled(&self) -> bool {
        self.admin_handler
            .as_ref()
            .is_some_and(|h| h.remote_http_admin_enabled())
    }

    pub fn is_active_trust_probe_target(&self, host: &str, port: u16) -> bool {
        self.admin_handler
            .as_ref()
            .is_some_and(|h| h.is_active_trust_probe_target(host, port))
    }

    pub async fn handle_admin_http(
        &self,
        req: Request<Incoming>,
        push_manager: Option<SharedPushManager>,
        peer_addr: Option<SocketAddr>,
    ) -> Response<AdminBoxBody> {
        if let Some(handler) = &self.admin_handler {
            handler.handle_http(req, push_manager, peer_addr).await
        } else {
            service_unavailable_admin_response()
        }
    }

    pub async fn handle_admin_https(
        &self,
        req: Request<Incoming>,
        push_manager: Option<SharedPushManager>,
        peer_addr: SocketAddr,
    ) -> Response<AdminBoxBody> {
        if let Some(handler) = &self.admin_handler {
            handler.handle_https(req, push_manager, peer_addr).await
        } else {
            service_unavailable_admin_response()
        }
    }

    pub async fn handle_sync_login_callback(
        &self,
        req: Request<Incoming>,
    ) -> Response<AdminBoxBody> {
        if let Some(handler) = &self.admin_handler {
            handler.handle_sync_login_callback(req).await
        } else {
            service_unavailable_admin_response()
        }
    }

    pub async fn handle_trust_probe_proxy_configured(
        &self,
        req: Request<Incoming>,
        peer_addr: SocketAddr,
        push_manager: Option<&SharedPushManager>,
    ) -> Response<AdminBoxBody> {
        if let Some(handler) = &self.admin_handler {
            handler
                .handle_trust_probe_proxy_configured(req, peer_addr, push_manager)
                .await
        } else {
            service_unavailable_admin_response()
        }
    }

    pub fn push_provider(&self) -> Arc<dyn PushDataProvider> {
        Arc::new(TrafficPushProvider::new(
            self.port(),
            self.traffic_db_store.clone(),
            self.metrics_collector.clone(),
        ))
    }

    // Builder helpers used by proxy server and tests
    pub fn with_traffic_db_store(mut self, store: TrafficDbStore) -> Self {
        self.traffic_db_store = Some(Arc::new(store));
        self
    }

    pub fn with_traffic_db_store_shared(mut self, store: SharedTrafficDbStore) -> Self {
        self.traffic_db_store = Some(store);
        self
    }

    pub fn with_body_store(mut self, store: SharedBodyStore) -> Self {
        self.body_store = Some(store);
        self
    }

    pub fn with_frame_store_shared(mut self, store: SharedFrameStore) -> Self {
        self.frame_store = Some(store);
        self
    }

    pub fn with_ws_payload_store(mut self, store: SharedWsPayloadStore) -> Self {
        self.ws_payload_store = Some(store);
        self
    }

    pub fn with_config_manager(mut self, cm: ConfigManager) -> Self {
        self.policies = Arc::new(PolicyCenter::open(cm.data_dir()));
        self.config_manager = Some(Arc::new(cm));
        self
    }

    pub fn with_config_manager_shared(mut self, cm: SharedConfigManager) -> Self {
        self.policies = Arc::new(PolicyCenter::open(cm.data_dir()));
        self.config_manager = Some(cm);
        self
    }

    pub fn with_values_storage(mut self, storage: ValuesStorage) -> Self {
        self.values_storage = Some(Arc::new(ParkingRwLock::new(storage)));
        self
    }

    pub fn with_access_control(mut self, access_control: SharedAccessControl) -> Self {
        self.access_control = Some(access_control);
        self
    }

    pub fn with_script_manager(mut self, manager: ScriptManager) -> Self {
        self.script_manager = Some(Arc::new(RwLock::new(manager)));
        self
    }

    pub fn with_max_body_buffer_size(self, size: usize) -> Self {
        self.set_max_body_buffer_size(size);
        self
    }

    pub fn with_max_body_probe_size(self, size: usize) -> Self {
        self.set_max_body_probe_size(size);
        self
    }

    pub fn with_super_performance_mode(self, enabled: bool) -> Self {
        self.set_super_performance_mode(enabled);
        self
    }

    pub fn with_binary_traffic_performance_mode(self, enabled: bool) -> Self {
        self.set_binary_traffic_performance_mode(enabled);
        self
    }

    pub fn with_breakpoint_timeout_ms(self, timeout_ms: u64) -> Self {
        self.breakpoint_manager.set_timeout_ms(timeout_ms);
        self
    }

    pub fn with_admin_handler(mut self, handler: Arc<dyn AdminRequestHandler>) -> Self {
        self.admin_handler = Some(handler);
        self
    }
}

fn service_unavailable_admin_response() -> Response<AdminBoxBody> {
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header("Content-Type", "text/plain; charset=utf-8")
        .body(
            Full::new(Bytes::from_static(b"Admin interface not enabled"))
                .map_err(|never| match never {})
                .boxed(),
        )
        .unwrap()
}

pub fn rule_share_error_response(error: &str) -> Response<crate::server::BoxBody> {
    Response::builder()
        .status(StatusCode::BAD_REQUEST)
        .header("Content-Type", "text/html; charset=utf-8")
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(
            Full::new(Bytes::from(bifrost_core::rule_share_error_html(error)))
                .map_err(|never| match never {})
                .boxed(),
        )
        .unwrap()
}

#[cfg(test)]
pub mod test_support {
    use super::*;
    use bifrost_traffic::{BodyStore, FrameStore, WsPayloadStore};
    use std::path::PathBuf;
    use std::time::Duration;
    use tempfile::TempDir;

    pub struct TestProxyRuntime {
        temp_dir: TempDir,
        state: Arc<ProxyRuntime>,
        pub config_manager: Arc<ConfigManager>,
        pub values_storage: SharedValuesStorage,
        pub traffic_db: SharedTrafficDbStore,
        pub body_store: SharedBodyStore,
        pub frame_store: SharedFrameStore,
        pub ws_payload_store: SharedWsPayloadStore,
    }

    #[derive(Debug, Clone, Copy, Default)]
    pub struct TestProxyRuntimeBuilder {
        port: u16,
    }

    impl TestProxyRuntime {
        pub fn builder() -> TestProxyRuntimeBuilder {
            TestProxyRuntimeBuilder::default()
        }

        pub fn state(&self) -> Arc<ProxyRuntime> {
            self.state.clone()
        }

        pub fn data_dir(&self) -> &std::path::Path {
            self.temp_dir.path()
        }

        pub fn push_manager(&self) -> SharedPushManager {
            Arc::new(bifrost_traffic::PushManager::new(
                self.state.push_provider(),
            ))
        }
    }

    impl TestProxyRuntimeBuilder {
        pub fn port(mut self, port: u16) -> Self {
            self.port = port;
            self
        }

        pub fn build(self) -> TestProxyRuntime {
            let temp_dir = TempDir::new().expect("create bifrost-proxy test data dir");
            let data_dir: PathBuf = temp_dir.path().to_path_buf();

            let values_storage_raw = ValuesStorage::with_dir(data_dir.join("values"))
                .expect("create test ValuesStorage");
            let config_manager =
                Arc::new(ConfigManager::new(data_dir.clone()).expect("create test ConfigManager"));

            let traffic_db =
                TrafficDbStore::new(data_dir.join("traffic"), 1024, 16 * 1024 * 1024, Some(24))
                    .expect("create test TrafficDbStore");
            let traffic_db_shared: SharedTrafficDbStore = Arc::new(traffic_db);

            let body_store_inner = BodyStore::new(
                data_dir.join("body_cache"),
                8 * 1024 * 1024,
                7,
                64 * 1024,
                Duration::from_millis(200),
            );
            let body_store: SharedBodyStore = Arc::new(ParkingRwLock::new(body_store_inner));

            let frame_store_inner = FrameStore::new(data_dir.clone(), Some(24));
            let frame_store: SharedFrameStore = Arc::new(frame_store_inner);

            let ws_payload_store_inner = WsPayloadStore::new(
                data_dir.clone(),
                64 * 1024,
                Duration::from_millis(200),
                32,
                7,
            );
            let ws_payload_store: SharedWsPayloadStore = Arc::new(ws_payload_store_inner);

            let state = ProxyRuntime::new(self.port)
                .with_values_storage(values_storage_raw)
                .with_traffic_db_store_shared(traffic_db_shared.clone())
                .with_body_store(body_store.clone())
                .with_frame_store_shared(frame_store.clone())
                .with_ws_payload_store(ws_payload_store.clone())
                .with_config_manager_shared(config_manager.clone());

            let state = Arc::new(state);
            let values_storage = state
                .values_storage
                .as_ref()
                .cloned()
                .expect("values_storage must be configured");

            TestProxyRuntime {
                temp_dir,
                state,
                config_manager,
                values_storage,
                traffic_db: traffic_db_shared,
                body_store,
                frame_store,
                ws_payload_store,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_core::{
        TemporaryPortActiveSummary, TemporaryPortBindRequest, TemporaryPortBinding,
        TemporaryPortError, TemporaryPortManager, TemporaryPortUpdateRequest,
    };
    use bifrost_traffic::{
        AsyncTrafficWriter, FrameDirection, FrameType, SocketStatus, WebSocketFrameRecord,
    };
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    struct StubTempPortManager;

    #[async_trait::async_trait]
    impl TemporaryPortManager for StubTempPortManager {
        async fn bind(
            &self,
            _req: TemporaryPortBindRequest,
        ) -> Result<TemporaryPortBinding, TemporaryPortError> {
            Err(TemporaryPortError::not_found("stub"))
        }

        async fn update(
            &self,
            _port: u16,
            _req: TemporaryPortUpdateRequest,
        ) -> Result<TemporaryPortBinding, TemporaryPortError> {
            Err(TemporaryPortError::not_found("stub"))
        }

        async fn destroy(&self, _port: u16) -> Result<TemporaryPortBinding, TemporaryPortError> {
            Err(TemporaryPortError::not_found("stub"))
        }

        async fn list(&self) -> Vec<TemporaryPortBinding> {
            Vec::new()
        }

        async fn show(&self, _port: u16) -> Result<TemporaryPortBinding, TemporaryPortError> {
            Err(TemporaryPortError::not_found("stub"))
        }

        async fn active_summary(
            &self,
            _port: u16,
        ) -> Result<TemporaryPortActiveSummary, TemporaryPortError> {
            Err(TemporaryPortError::not_found("stub"))
        }
    }

    struct StubAdminHandler;

    #[async_trait::async_trait]
    impl AdminRequestHandler for StubAdminHandler {
        async fn handle_http(
            &self,
            _req: Request<Incoming>,
            _push_manager: Option<SharedPushManager>,
            _peer_addr: Option<SocketAddr>,
        ) -> Response<AdminBoxBody> {
            Response::builder()
                .status(StatusCode::OK)
                .body(
                    Full::new(Bytes::from_static(b"http-ok"))
                        .map_err(|never| match never {})
                        .boxed(),
                )
                .unwrap()
        }

        async fn handle_https(
            &self,
            _req: Request<Incoming>,
            _push_manager: Option<SharedPushManager>,
            _peer_addr: SocketAddr,
        ) -> Response<AdminBoxBody> {
            Response::builder()
                .status(StatusCode::ACCEPTED)
                .body(
                    Full::new(Bytes::from_static(b"https-ok"))
                        .map_err(|never| match never {})
                        .boxed(),
                )
                .unwrap()
        }

        async fn handle_sync_login_callback(
            &self,
            _req: Request<Incoming>,
        ) -> Response<AdminBoxBody> {
            Response::builder()
                .status(StatusCode::CREATED)
                .body(
                    Full::new(Bytes::from_static(b"sync-ok"))
                        .map_err(|never| match never {})
                        .boxed(),
                )
                .unwrap()
        }

        async fn handle_trust_probe_proxy_configured(
            &self,
            _req: Request<Incoming>,
            _peer_addr: SocketAddr,
            _push_manager: Option<&SharedPushManager>,
        ) -> Response<AdminBoxBody> {
            Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(
                    Full::new(Bytes::new())
                        .map_err(|never| match never {})
                        .boxed(),
                )
                .unwrap()
        }

        fn is_active_trust_probe_target(&self, host: &str, port: u16) -> bool {
            host == "127.0.0.1" && port == 18081
        }

        fn remote_http_admin_enabled(&self) -> bool {
            true
        }

        fn badge_rules_json(&self) -> String {
            r#"{"rules":["demo"]}"#.to_string()
        }
    }

    async fn dispatch_single_request<F, Fut>(handler: F) -> u16
    where
        F: FnOnce(Request<Incoming>, SocketAddr) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Response<AdminBoxBody>> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let slot = Arc::new(tokio::sync::Mutex::new(Some(handler)));
        let server = tokio::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            let slot = Arc::clone(&slot);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(
                    TokioIo::new(stream),
                    service_fn(move |req| {
                        let slot = Arc::clone(&slot);
                        async move {
                            let f = slot.lock().await.take().unwrap();
                            Ok::<_, std::convert::Infallible>(f(req, peer).await)
                        }
                    }),
                )
                .await;
        });
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(
                b"GET /test HTTP/1.1
Host: 127.0.0.1
Connection: close

",
            )
            .await
            .unwrap();
        let mut buf = Vec::new();
        client.read_to_end(&mut buf).await.unwrap();
        let _ = server.await;
        let line = std::str::from_utf8(&buf)
            .unwrap()
            .lines()
            .next()
            .unwrap_or_default();
        line.split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap()
    }

    #[test]
    fn proxy_runtime_flags_reconcile_and_fallback_helpers() {
        let rt = ProxyRuntime::new(18080)
            .with_max_body_buffer_size(2048)
            .with_max_body_probe_size(512)
            .with_super_performance_mode(true)
            .with_binary_traffic_performance_mode(false)
            .with_breakpoint_timeout_ms(10_000);
        assert_eq!(rt.port(), 18080);
        rt.set_port(18081);
        assert_eq!(rt.port(), 18081);
        assert_eq!(rt.get_max_body_buffer_size(), 2048);
        assert_eq!(rt.get_max_body_probe_size(), 512);
        assert!(rt.get_super_performance_mode());
        assert!(!rt.get_binary_traffic_performance_mode());
        assert!(rt.metadata_only("missing"));
        assert!(!rt.remote_http_admin_enabled());
        assert!(!rt.is_active_trust_probe_target("127.0.0.1", 18081));
        assert!(rt.badge_rules_json().contains("\"share_env\""));
        assert!(rt.temporary_port_manager().is_none());
        assert!(rt.process_resolver_diagnostics().is_none());

        rt.set_process_resolver_diagnostics(Arc::new(ProcessResolverDiagnostics::default()));
        assert!(rt.process_resolver_diagnostics().is_some());
        rt.set_temporary_port_manager(Arc::new(StubTempPortManager));
        assert!(rt.temporary_port_manager().is_some());

        // Plain HTTP record returns early from reconcile
        let mut plain_rec =
            TrafficRecord::new("plain-1".into(), "GET".into(), "http://example.test".into());
        rt.reconcile_traffic_record(&mut plain_rec);
        assert!(plain_rec.socket_status.is_none());

        let mut ws_rec =
            TrafficRecord::new("ws-1".into(), "GET".into(), "ws://example.test".into());
        ws_rec.is_websocket = true;
        ws_rec.socket_status = Some(SocketStatus {
            is_open: true,
            send_bytes: 10,
            receive_bytes: 20,
            frame_count: 2,
            ..Default::default()
        });
        rt.reconcile_traffic_record(&mut ws_rec);
        assert!(!ws_rec.socket_status.as_ref().unwrap().is_open);
        assert_eq!(ws_rec.upload_bytes, 10);
        assert_eq!(ws_rec.download_bytes, 20);

        let mut sse_rec =
            TrafficRecord::new("sse-1".into(), "GET".into(), "http://example.test".into());
        sse_rec.is_sse = true;
        sse_rec.frame_count = 3;
        rt.reconcile_traffic_record(&mut sse_rec);
        assert!(!sse_rec.socket_status.as_ref().unwrap().is_open);
        assert_eq!(sse_rec.last_frame_id, 3);

        // No-store fallback paths for record_traffic and update_traffic_by_id
        rt.set_super_performance_mode(false);
        rt.record_traffic(TrafficRecord::new(
            "drop-1".into(),
            "GET".into(),
            "http://example.test".into(),
        ));
        rt.update_traffic_by_id("drop-1", |r| r.status = 200);

        let err_resp = rule_share_error_response("bad <rule>");
        assert_eq!(err_resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            service_unavailable_admin_response().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn proxy_runtime_records_reconciles_and_delegates_admin_handlers() {
        let harness = test_support::TestProxyRuntime::builder()
            .port(19901)
            .build();
        let state = harness.state();
        assert_eq!(state.port(), 19901);
        assert!(harness.data_dir().exists());
        let pm = harness.push_manager();
        assert_eq!(pm.client_count(), 0);

        // Direct TrafficDbStore record + update_client_process
        state.record_traffic(TrafficRecord::new(
            "rec-1".into(),
            "GET".into(),
            "http://example.test".into(),
        ));
        state.update_client_process("rec-1", "curl".into(), 42, Some("/usr/bin/curl".into()));
        let saved = harness.traffic_db.get_by_id("rec-1").unwrap();
        assert_eq!(saved.client_app.as_deref(), Some("curl"));
        assert_eq!(saved.client_pid, Some(42));

        // Super performance mode metadata record + update
        state.set_super_performance_mode(true);
        state.record_traffic(TrafficRecord::new(
            "meta-1".into(),
            "GET".into(),
            "http://meta.test".into(),
        ));
        assert!(state.metadata_only("meta-1"));
        state.update_traffic_by_id("meta-1", |r| r.status = 204);
        state.set_super_performance_mode(false);
        assert!(state.metadata_only("meta-1"));

        // AsyncTrafficWriter record + update
        let (writer, _rx) = AsyncTrafficWriter::new(16);
        let mut async_rt =
            ProxyRuntime::new(19902).with_traffic_db_store_shared(harness.traffic_db.clone());
        async_rt.async_traffic_writer = Some(Arc::new(writer));
        async_rt.record_traffic(TrafficRecord::new(
            "async-1".into(),
            "POST".into(),
            "http://async.test".into(),
        ));
        async_rt.update_traffic_by_id("async-1", |r| r.status = 201);

        // Active socket status reconciliation across sse_hub, connection_monitor, and frame_store
        state.sse_hub.register("sse-live");
        state.sse_hub.add_receive_bytes("sse-live", 12);
        state.sse_hub.add_receive_event("sse-live");
        let mut sse_live =
            TrafficRecord::new("sse-live".into(), "GET".into(), "http://sse.test".into());
        sse_live.is_sse = true;
        state.reconcile_traffic_record(&mut sse_live);
        assert!(sse_live.socket_status.as_ref().unwrap().is_open);
        assert!(sse_live.response_size >= 12);

        state.connection_monitor.register_connection("ws-live");
        let mut ws_live =
            TrafficRecord::new("ws-live".into(), "GET".into(), "ws://live.test".into());
        ws_live.is_websocket = true;
        state.reconcile_traffic_record(&mut ws_live);
        assert!(ws_live.socket_status.as_ref().unwrap().is_open);

        let frame = WebSocketFrameRecord {
            frame_id: 1,
            timestamp: 1_700_000_000,
            direction: FrameDirection::Send,
            frame_type: FrameType::Text,
            payload_size: 5,
            payload_is_text: true,
            payload_preview: Some("hello".into()),
            payload_ref: None,
            is_masked: false,
            is_fin: true,
            raw_payload_size: None,
            raw_payload_is_text: None,
            raw_payload_preview: None,
            raw_payload_ref: None,
        };
        let _ = harness.frame_store.append_frame("ws-stored", &frame);
        harness.frame_store.flush();
        let mut ws_stored =
            TrafficRecord::new("ws-stored".into(), "GET".into(), "ws://stored.test".into());
        ws_stored.is_websocket = true;
        state.reconcile_traffic_record(&mut ws_stored);
        assert_eq!(ws_stored.frame_count, 1);

        // VPN flow meter creation
        let _meter = state.vpn_flow(
            bifrost_traffic::usage::Identity {
                account: None,
                device: Some("dev-1"),
                host: "example.test",
                client_ip: "127.0.0.1",
            },
            "wg",
            51820,
            40000,
            None,
            bifrost_traffic::usage::Transport::Tcp(443),
        );

        // AdminRequestHandler fallback (None) vs delegated (Some)
        let rt_no_handler = Arc::new(ProxyRuntime::new(18081));
        let rt_c = Arc::clone(&rt_no_handler);
        assert_eq!(
            dispatch_single_request(move |req, peer| async move {
                rt_c.handle_admin_http(req, None, Some(peer)).await
            })
            .await,
            503
        );
        let rt_c = Arc::clone(&rt_no_handler);
        assert_eq!(
            dispatch_single_request(move |req, peer| async move {
                rt_c.handle_admin_https(req, None, peer).await
            })
            .await,
            503
        );
        let rt_c = Arc::clone(&rt_no_handler);
        assert_eq!(
            dispatch_single_request(move |req, _| async move {
                rt_c.handle_sync_login_callback(req).await
            })
            .await,
            503
        );
        let rt_c = Arc::clone(&rt_no_handler);
        assert_eq!(
            dispatch_single_request(move |req, peer| async move {
                rt_c.handle_trust_probe_proxy_configured(req, peer, None)
                    .await
            })
            .await,
            503
        );

        let rt_with_handler =
            Arc::new(ProxyRuntime::new(18081).with_admin_handler(Arc::new(StubAdminHandler)));
        assert!(rt_with_handler.remote_http_admin_enabled());
        assert!(rt_with_handler.is_active_trust_probe_target("127.0.0.1", 18081));
        assert_eq!(rt_with_handler.badge_rules_json(), r#"{"rules":["demo"]}"#);

        let rt_c = Arc::clone(&rt_with_handler);
        assert_eq!(
            dispatch_single_request(move |req, peer| async move {
                rt_c.handle_admin_http(req, None, Some(peer)).await
            })
            .await,
            200
        );
        let rt_c = Arc::clone(&rt_with_handler);
        assert_eq!(
            dispatch_single_request(move |req, peer| async move {
                rt_c.handle_admin_https(req, None, peer).await
            })
            .await,
            202
        );
        let rt_c = Arc::clone(&rt_with_handler);
        assert_eq!(
            dispatch_single_request(move |req, _| async move {
                rt_c.handle_sync_login_callback(req).await
            })
            .await,
            201
        );
        let rt_c = Arc::clone(&rt_with_handler);
        assert_eq!(
            dispatch_single_request(move |req, peer| async move {
                rt_c.handle_trust_probe_proxy_configured(req, peer, None)
                    .await
            })
            .await,
            204
        );
    }
}
