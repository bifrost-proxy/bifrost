#![recursion_limit = "512"]
// Admin handlers intentionally return complete HTTP/WebSocket errors so callers
// can forward status, headers, and bodies without a second error conversion.
// Boxing these cold-path values would complicate every handler boundary for no
// measured data-plane benefit.
#![allow(clippy::result_large_err)]

pub mod admin_audit;
mod admin_auth;
pub mod admin_auth_db;
mod app_icon;
pub mod auth_inspect;
pub mod cors;
mod database;
mod handlers;
pub mod im_gateway;
pub mod mobile_availability;
pub mod notification_db;
pub mod openapi;
pub mod owner_command;
pub mod plugins;
pub mod policy;
mod port_rebind;
pub mod push;
mod query_service;
pub mod remote_invoke;
pub mod replay;
pub(crate) mod replay_body_rules;
mod replay_content_encoding;
pub mod replay_db;
pub mod replay_executor;
pub(crate) mod replay_response_rules;
pub(crate) mod replay_scripts;
pub mod request_rules;
mod router;
pub mod rule_share_import;
mod security;
mod state;
mod static_files;
pub mod status_printer;
mod version_check;
pub mod vpn;
pub mod vpn_client;
pub mod worker_runtime;

#[cfg(any(test, feature = "test-support"))]
pub mod test_env;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;

// Re-export domain crate modules for 100% backward compatibility.
pub use bifrost_core::{network, temp_ports};
pub use bifrost_policy::{client_trust_tracker, ip_tls_pending};
pub use bifrost_traffic::{
    async_traffic, body_store, breakpoint, connection_monitor, connection_registry, devtools,
    frame_store, metrics, resource_alerts, search, sse, traffic, traffic_db, usage,
    ws_payload_store,
};

pub use admin_auth::{
    get_admin_username, get_failed_login_count, has_admin_password, is_remote_access_enabled,
    record_failed_login, reset_failed_login_count, revoke_all_admin_sessions,
    set_admin_password_hash, set_admin_username, set_remote_access_enabled, validate_admin_jwt,
    validate_password_strength, AdminJwtClaims, MAX_LOGIN_ATTEMPTS, MIN_PASSWORD_LENGTH,
};
pub use app_icon::{create_app_icon_cache, run_app_icon_worker, AppIconCache, SharedAppIconCache};
pub use bifrost_core::{
    ProxyCertificate, RuleSetRef, SharedTemporaryPortManager, TemporaryPortActiveSummary,
    TemporaryPortBindRequest, TemporaryPortBinding, TemporaryPortError, TemporaryPortManager,
    TemporaryPortRuleItem, TemporaryPortStatus, TemporaryPortUpdateRequest, ADMIN_PATH_PREFIX,
    CERT_PUBLIC_PATH_PREFIX, MOBILE_PUBLIC_PATH_PREFIX, PROXY_PUBLIC_PATH_PREFIX,
    TRUST_PROBE_PROXY_CONFIG_HOST, TRUST_PROBE_PROXY_CONFIG_PATH, TRUST_PROBE_PUBLIC_PATH_PREFIX,
    TRUST_PROBE_SHORT_PUBLIC_PATH,
};
pub use bifrost_policy::{
    classify_tls_accept_error, ClientTlsTrustTracker, ClientTrustEvent, ClientTrustSummary,
    DomainFailureSummary, IpTlsPendingManager, PendingIpTls, PendingIpTlsEvent,
    SharedClientTrustTracker, SharedIpTlsPendingManager, TlsAcceptFailureReason,
};
pub use bifrost_script::{ScriptManager, SharedScriptManager};
pub use bifrost_storage::{RuntimeConfig, SharedRuntimeConfig};
pub use bifrost_traffic::connection_monitor::WebSocketFrameRecord;
pub use bifrost_traffic::connection_registry::ConfigChangeEvent;
pub use bifrost_traffic::{
    assemble_openai_like_response_body_from_text, parse_sse_event, parse_sse_events_from_text,
    runtime_version, set_runtime_version, start_async_traffic_processor, start_body_cleanup_task,
    start_connection_cleanup_task, start_db_cleanup_task, start_frame_cleanup_task,
    start_metrics_collector_task, start_ws_payload_cleanup_task, AdminBoxBody, AdminRequestHandler,
    AsyncTrafficWriter, BodyRef, BodyStore, BodyStreamWriter, ConnectionInfo, ConnectionMonitor,
    ConnectionRegistry, Direction, FilterCondition, FrameDirection, FrameStore, FrameStoreStats,
    FrameType, IncrementalContentDecoder, MatchLocation, MatchedRule, MetricsCollector,
    MetricsSnapshot, QueryParams, QueryResult, RequestTiming, SearchEngine, SearchFilters,
    SearchRequest, SearchResponse, SearchResultItem, SearchScope, SharedAsyncTrafficWriter,
    SharedBodyStore, SharedConnectionMonitor, SharedConnectionRegistry, SharedFrameStore,
    SharedTrafficDbStore, SharedWsPayloadStore, SocketStatus, SseEvent, SseHub, StoredBodyMetadata,
    TrafficBodyMetadata, TrafficCommand, TrafficDbStats, TrafficDbStore, TrafficFlags,
    TrafficRecord, TrafficStoreEvent, TrafficSummaryCompact, TrafficType, TrafficTypeMetrics,
    WsPayloadStore, WsPayloadStoreConfigUpdate, MAX_OPENAI_LIKE_SSE_ASSEMBLY_INPUT_BYTES,
    TRAFFIC_BODY_METADATA_VERSION,
};
pub use handlers::im_gateway::{ImGatewayService, SharedImGatewayService};
pub use handlers::remote_invoke::SharedRemoteInvokeWorker;
pub use handlers::rule_share_confirm::rule_share_error_response;
pub use handlers::sync::handle_sync_login_callback;
pub use handlers::trust_probe::{
    handle_trust_probe_proxy_configured_request, is_active_trust_probe_target,
};
pub use notification_db::{
    count_notifications, count_unread, create_notification, list_notifications, mark_all_as_read,
    update_notification_status, CreateNotification, NotificationRecord,
};
pub use port_rebind::{
    PortRebindManager, PortRebindRequest, PortRebindResponse, SharedPortRebindManager,
};
pub use push::{start_push_tasks, PushManager, SharedPushManager};
pub use query_service::{
    search_request_from_command, traffic_list_params_from_command, AdminQueryService,
};
pub use remote_invoke::{
    identity::Identity as RemoteInvokeIdentity, types::RemoteInvokeConfig,
    worker::RemoteInvokeWorker,
};
pub use replay_db::{
    ReplayDbStore, ReplayGroup, ReplayHistory, ReplayRequest, ReplayRequestSummary, RuleConfig,
    RuleMode, SharedReplayDbStore, MAX_CONCURRENT_REPLAYS, MAX_HISTORY, MAX_REQUESTS,
};
pub use replay_executor::{
    ReplayError, ReplayExecuteRequest, ReplayExecuteResponse, ReplayExecutor, ReplayRequestData,
    SharedReplayExecutor,
};
pub use request_rules::{
    apply_all_request_rules, apply_host_rule, apply_url_rules, build_applied_rules, AppliedRequest,
    AppliedRules,
};
pub use router::AdminRouter;
pub use security::{is_cert_public_request, is_valid_admin_request, AdminSecurityConfig};
pub use state::{
    start_total_disk_cleanup_task, AdminState, SharedAccessControl,
    SharedSystemProxyLifecycleHelperState, SharedSystemProxyManager, SharedTrayLaunchCallback,
    SharedValuesStorage, SystemProxyLifecycleHelperState,
};
pub use version_check::{SharedVersionChecker, VersionCheckResponse, VersionChecker};
