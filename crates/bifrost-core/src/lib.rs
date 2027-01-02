pub mod access_control;
pub mod admin_constants;
pub mod admin_http;
pub mod bifrost_file;
mod cli_proxy_env;
pub mod dns_endpoint;
pub mod error;
pub mod executable_resolver;
pub mod file_access;
pub mod http_client;
pub mod limits;
pub mod logging;
pub mod matcher;
pub mod native_cert_cache;
pub mod network;
pub mod panic_handler;
pub mod process_alias;
pub mod process_environment;
pub mod process_resolver_diagnostics;
pub mod process_start_time;
pub mod protocol;
pub mod rule;
pub mod rule_share;
pub mod runtime_stability;
pub mod shell_proxy;
pub mod syntax;
pub mod system_proxy;
pub mod system_proxy_diagnostics;
pub mod system_proxy_launchd;
pub mod system_proxy_recovery;
pub mod temp_ports;
pub mod text;
pub mod upgrade_progress;
pub mod version_check;

pub use access_control::{
    AccessControlConfig, AccessDecision, AccessMode, ClientAccessControl, PendingAuth,
    ProxyAuthRateLimiter, UserPassAccountConfig, UserPassAccountStatus, UserPassAuthConfig,
    UserPassAuthStatus,
};
pub use cli_proxy_env::{
    create_combined_ca_bundle, CliProxyEnvironmentConfig, CliProxyEnvironmentManager,
    CliProxyEnvironmentResult, CliProxyShell,
};
pub use error::{BifrostError, Result};
pub use executable_resolver::{
    build_windows_batch_invocation, effective_executable_path_for_env, explicit_env_value,
    has_explicit_path_env, is_windows_batch_shim_path, is_windows_native_executable_path,
    parse_windows_pathext, quote_windows_cmd_arg, resolve_executable_for_env,
    resolve_windows_cmd_exe, resolve_windows_cmd_exe_from, resolve_windows_executable_in_dirs,
    strip_windows_executable_extension, ResolvedExecutable, WindowsBatchInvocation,
    DEFAULT_WINDOWS_PATHEXT,
};
pub use http_client::{
    apply_remote_relay_headers, direct_blocking_plaintext_reqwest_client_builder,
    direct_blocking_reqwest_client_builder, direct_reqwest_client_builder,
    direct_sse_reqwest_client_builder, direct_ureq_agent, direct_ureq_agent_builder,
    format_reqwest_error, github_blocking_reqwest_client_builder, github_reqwest_client_builder,
    load_reqwest_certificate, outbound_blocking_reqwest_client_builder, outbound_reqwest_client,
    outbound_reqwest_client_builder, parse_remote_relay_headers, proxied_reqwest_client_builder,
    remote_relay_headers_from_env, remote_relay_reqwest_client_builder,
    remote_relay_sse_reqwest_client_builder, BIFROST_CA_BUNDLE_ENV, BIFROST_CA_DIR_ENV,
    BIFROST_UNSAFE_SSL_ENV, GITHUB_CA_BUNDLE_ENV, GITHUB_CA_DIR_ENV, GITHUB_UNSAFE_SSL_ENV,
    REMOTE_RELAY_CA_BUNDLE_ENV, REMOTE_RELAY_HEADERS_ENV, REMOTE_UNSAFE_SSL_ENV,
    UPGRADE_CA_BUNDLE_ENV, UPGRADE_CA_DIR_ENV, UPGRADE_UNSAFE_SSL_ENV,
};
pub use logging::{
    cleanup_bifrost_log_dir, init_logging, init_logging_with_config, init_stderr_logging,
    reinit_logging_for_daemon, rotate_daemon_err_log, LogConfig, LogGuard, LogOutput,
    DEFAULT_LOG_DIR_MAX_BYTES, DEFAULT_LOG_RETENTION_DAYS,
};
pub use matcher::{
    factory::parse_pattern, DomainMatcher, IpMatcher, MatchResult, Matcher, RegexMatcher,
    WildcardMatcher,
};
pub use native_cert_cache::{invalidate_native_certificate_cache, native_certificates_der};
pub use panic_handler::{install_panic_hook, spawn_with_panic_guard};
pub use process_alias::process_alias_executable;
pub use process_environment::{
    augment_executable_path, expand_windows_env_vars, inherited_executable_path,
    is_unix_root_work_dir, is_windows_system_work_dir, join_windows_path_entries,
    merge_windows_executable_path_entries, normalize_windows_path_dedup_key,
    resolve_default_work_dir, resolve_default_work_dir_for_platform, resolve_default_work_dir_opt,
    split_windows_path_entries, windows_common_executable_directories, WindowsExecutablePathInputs,
    EXTERNAL_CLI_WORKER_ENV,
};
pub use process_resolver_diagnostics::{
    ProcessResolverDiagnostics, ProcessResolverDiagnosticsSnapshot,
};
pub use process_start_time::{
    current_process_start_time_ms, get_process_start_time_ms, start_times_match, StartTimeMatch,
    START_TIME_MATCH_TOLERANCE_MS,
};
pub use protocol::*;
pub use rule::{
    create_shared_store, expand_rule_references, expand_rule_references_strict,
    expand_rule_references_to_result, extract_inline_variables, parse_json_replace_pairs,
    parse_line, parse_rule_header_pairs, parse_rule_key_value_pairs, parse_rules,
    parse_rules_tolerant, rule_reference_name, validate_rule_syntax_report, validate_rules,
    validate_rules_with_context, CodeFix, CompositeValueStore, MemoryValueStore, ParseError,
    ParseErrorSeverity, ParseResult, RequestContext, RequestContextBuilder, ResolvedRule,
    ResolvedRules, Rule, RuleGroup, RuleGroupManager, RuleParser, RuleReferenceError,
    RuleSyntaxGuidance, RuleSyntaxReport, RulesResolver, ScriptReference, SharedValueStore,
    TemplateEngine, ValidationResult, ValueStore, VariableInfo,
};
pub use runtime_stability::{
    current_resource_pressure, heavy_tasks_allowed, payload_persistence_allowed,
    publish_resource_pressure, scripts_allowed, PressureInputs, PressureThresholds,
    ResourcePressureController, ResourcePressureLevel, RuntimeHealthSnapshot,
};
pub use shell_proxy::{ShellProxyManager, ShellProxyStatus, ShellType};
pub use syntax::{
    get_all_protocols, get_filter_value_specs, get_pattern_types, get_syntax_info,
    get_template_variables, validate_filter_value, FilterValidationError, PatternInfo,
    ProtocolInfo, ProtocolValueSpec, SyntaxInfo, TemplateVariableInfo, ValueHint,
};
pub use system_proxy::{
    repair_system_proxy_lock_permissions, GuardedSystemProxyTransition,
    ManagedSystemProxyOwnership, ProxyBackup, SystemProxyDisableOutcome, SystemProxyManager,
};
pub use system_proxy_diagnostics::{
    append_system_proxy_event, read_recent_system_proxy_events, read_system_proxy_owner_state,
    update_system_proxy_owner_state, SystemProxyLifecycleEvent, SystemProxyOwnerState,
};
pub use system_proxy_launchd::{
    consume_stop_restore_suppression, consume_system_proxy_shutdown_mode,
    consume_system_proxy_shutdown_mode_if, install_launchd_cleanup,
    install_launchd_cleanup_with_gui_auth, launchd_status, launchd_status_for_config,
    read_system_proxy_shutdown_mode, read_system_proxy_shutdown_mode_checked, render_launchd_plist,
    try_write_system_proxy_restart_handoff, uninstall_launchd_cleanup,
    uninstall_launchd_cleanup_with_gui_auth, write_system_proxy_shutdown_mode,
    SystemProxyLaunchdConfig, SystemProxyLaunchdMode, SystemProxyLaunchdRecoveryOutcome,
    SystemProxyLaunchdStatus, SystemProxyShutdownMode,
};
pub use system_proxy_recovery::{
    is_retryable_recovery_error, retry_with_policy, RECOVERY_RETRY_INTERVAL, RECOVERY_RETRY_WINDOW,
};

pub use admin_constants::{
    is_allowed_admin_origin_for_host, is_allowed_host, is_allowed_origin, is_cert_public_path,
    is_cert_public_request, is_valid_admin_request, is_valid_admin_request_parts,
    origin_matches_host, rule_share_error_html, AdminSecurityConfig, ProxyCertificate,
    ADMIN_PATH_PREFIX, CERT_PUBLIC_PATH_PREFIX, MOBILE_PUBLIC_PATH_PREFIX,
    PROXY_PUBLIC_PATH_PREFIX, TRUST_PROBE_PROXY_CONFIG_HOST, TRUST_PROBE_PROXY_CONFIG_PATH,
    TRUST_PROBE_PUBLIC_PATH_PREFIX, TRUST_PROBE_SHORT_PUBLIC_PATH,
};
pub use temp_ports::{
    RuleSetRef, SharedTemporaryPortManager, TemporaryPortActiveSummary, TemporaryPortBindRequest,
    TemporaryPortBinding, TemporaryPortError, TemporaryPortManager, TemporaryPortRuleItem,
    TemporaryPortStatus, TemporaryPortUpdateRequest,
};
