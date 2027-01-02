use std::path::{Path, PathBuf};
use std::sync::Arc;

use bifrost_core::{BifrostError, Result};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, RwLock};
use tracing::info;

use self::state_writer::StateWriter;
use crate::config_file::{
    lock_config_file, read_optional_system_proxy_config, replace_config_file,
};
use crate::local_secrets::LocalSecretKey;
use crate::rules::{RuleFile, RulesStorage};
use crate::state::StateManager;
use crate::unified_config::{
    AccessConfigUpdate, SandboxConfig, SandboxConfigUpdate, ServerConfig, ServerConfigUpdate,
    SyncConfig, SyncConfigUpdate, SystemProxyConfigUpdate, TlsConfig, TlsConfigUpdate,
    TrafficConfig, TrafficConfigUpdate, TrayConfig, TrayConfigUpdate, UiConfig, UiConfigUpdate,
    UnifiedConfig,
};
use crate::values::ValuesStorage;
use crate::{
    LegacyBifrostConfig, MAX_BREAKPOINT_TIMEOUT_MS, MAX_TRAFFIC_MAX_DB_SIZE_BYTES,
    MAX_TRAFFIC_MAX_RECORDS, MIN_BREAKPOINT_TIMEOUT_MS, MIN_TRAFFIC_MAX_DB_SIZE_BYTES,
    MIN_TRAFFIC_MAX_RECORDS,
};

mod state_writer;

pub type SharedConfigManager = Arc<ConfigManager>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesChangeOrigin {
    LocalApi,
    Filesystem,
    RemoteSync,
    Unknown,
}

impl RulesChangeOrigin {
    pub fn should_wake_sync(self) -> bool {
        matches!(self, Self::LocalApi | Self::Filesystem | Self::Unknown)
    }
}

#[derive(Debug, Clone)]
pub enum ConfigChangeEvent {
    TlsConfigChanged(TlsConfig),
    AccessConfigChanged,
    SystemProxyConfigChanged,
    TrayConfigChanged,
    SandboxConfigChanged,
    ServerConfigChanged,
    TrafficConfigChanged,
    SyncConfigChanged,
    RulesChanged(RulesChangeOrigin),
    ScriptsChanged,
    ValuesChanged(String),
    StateChanged,
}

impl ConfigChangeEvent {
    pub fn rules_changed(origin: RulesChangeOrigin) -> Self {
        Self::RulesChanged(origin)
    }

    pub fn is_rules_changed(&self) -> bool {
        matches!(self, Self::RulesChanged(_))
    }
}

// Equal-length edits can share an mtime, especially on Windows. Compare the
// bytes we parse, including when suppressing a previously invalid edit.
type TuningStamp = [u8; 32];

#[derive(Debug, Default)]
struct DiskTuningWatch {
    last_checked: Option<std::time::Instant>,
    last_stamp: Option<TuningStamp>,
    last_invalid_stamp: Option<TuningStamp>,
}

#[derive(serde::Deserialize, Default)]
struct DiskVpnTuningFile {
    #[serde(default)]
    vpn: Option<DiskVpnTuningSection>,
}

#[derive(serde::Deserialize, Default)]
struct DiskVpnTuningSection {
    #[serde(default)]
    quic: Option<crate::VpnQuic>,
    #[serde(default)]
    tunnel: Option<crate::TunnelTuning>,
}

const DISK_TUNING_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

pub struct ConfigManager {
    pub attribution: Arc<crate::AttributionSettings>,
    data_dir: PathBuf,
    config: RwLock<UnifiedConfig>,
    tunnel_cache: std::sync::RwLock<crate::TunnelTuning>,
    disk_tuning_watch: std::sync::Mutex<DiskTuningWatch>,
    rules_storage: RwLock<RulesStorage>,
    values_storage: RwLock<ValuesStorage>,
    state_manager: Arc<StateWriter>,
    change_notifier: broadcast::Sender<ConfigChangeEvent>,
}

impl ConfigManager {
    pub fn new(data_dir: PathBuf) -> Result<Self> {
        Self::init_data_dir(&data_dir)?;

        let mut config = Self::load_config_with_migration(&data_dir)?;
        let original_max_records = config.traffic.max_records;
        let original_max_db_size_bytes = config.traffic.max_db_size_bytes;
        let normalized_system_proxy_bypass = config.system_proxy.normalize_legacy_default_bypass();
        config.traffic.normalize();
        Self::decrypt_userpass_secrets(&data_dir, &mut config)?;
        if config.traffic.max_records != original_max_records
            || config.traffic.max_db_size_bytes != original_max_db_size_bytes
            || normalized_system_proxy_bypass
        {
            if config.traffic.max_db_size_bytes != original_max_db_size_bytes {
                tracing::warn!(
                    old = original_max_db_size_bytes,
                    new = config.traffic.max_db_size_bytes,
                    "[CONFIG] max_db_size_bytes was out of range, normalized"
                );
            }
            if normalized_system_proxy_bypass {
                tracing::info!(
                    "[CONFIG] migrated legacy default system proxy bypass to keep bifrost.local proxy-routable"
                );
            }
            Self::save_config_to_file(&data_dir.join("config.toml"), &config)?;
        }
        let rules_dir = data_dir.join("rules");
        let values_dir = data_dir.join("values");
        let rules_storage = RulesStorage::with_dir(rules_dir)?;
        let values_storage = ValuesStorage::with_dir(values_dir)?;
        let state_manager = StateManager::with_file(data_dir.join("state.json"))?;

        let (change_notifier, _) = broadcast::channel(100);

        let initial_tunnel = config.vpn.as_ref().map(|v| v.tunnel).unwrap_or_default();
        let initial_stamp = Self::read_file_stamp(&data_dir.join("config.toml"));
        Ok(Self {
            data_dir,
            attribution: Arc::new(crate::AttributionSettings::new(
                config.traffic.process_attribution,
            )),
            config: RwLock::new(config),
            tunnel_cache: std::sync::RwLock::new(initial_tunnel),
            disk_tuning_watch: std::sync::Mutex::new(DiskTuningWatch {
                last_checked: Some(std::time::Instant::now()),
                last_stamp: initial_stamp,
                last_invalid_stamp: None,
            }),
            rules_storage: RwLock::new(rules_storage),
            values_storage: RwLock::new(values_storage),
            state_manager: Arc::new(StateWriter::new(state_manager)),
            change_notifier,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub async fn config(&self) -> UnifiedConfig {
        self.config.read().await.clone()
    }

    /// 在非 async 上下文中尝试读取配置（不会阻塞）。
    ///
    /// 典型用法：在同步代码路径（例如 body tee/drop）里获取少量配置项；
    /// 如果当前锁被占用，则返回 `None`，调用方应使用安全默认值回退。
    pub fn try_config(&self) -> Option<UnifiedConfig> {
        self.config.try_read().ok().map(|g| g.clone())
    }

    fn read_file_stamp(path: &Path) -> Option<TuningStamp> {
        Some(Sha256::digest(std::fs::read(path).ok()?).into())
    }

    fn tuning_changed(&self, stamp: TuningStamp) -> bool {
        let watch = self
            .disk_tuning_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Some(stamp) != watch.last_stamp && Some(stamp) != watch.last_invalid_stamp
    }

    fn record_disk_stamp(&self) {
        self.record_tuning_stamp(Self::read_file_stamp(&self.data_dir.join("config.toml")));
    }

    fn record_tuning_stamp(&self, stamp: Option<TuningStamp>) {
        let mut watch = self
            .disk_tuning_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        watch.last_checked = Some(std::time::Instant::now());
        watch.last_stamp = stamp;
        watch.last_invalid_stamp = None;
    }

    fn record_invalid_disk_tuning(
        &self,
        config_path: &Path,
        stamp: Option<TuningStamp>,
        reason: &str,
    ) {
        let mut watch = self
            .disk_tuning_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        watch.last_checked = Some(std::time::Instant::now());
        if watch.last_invalid_stamp != stamp {
            watch.last_invalid_stamp = stamp;
            tracing::warn!(
                error = reason,
                path = %config_path.display(),
                "[CONFIG] Ignoring invalid VPN tuning edit in config.toml"
            );
        }
    }

    fn merge_disk_vpn_tuning_if_modified(&self, target: &mut UnifiedConfig) {
        let config_path = self.data_dir.join("config.toml");
        let Ok(content) = std::fs::read_to_string(&config_path) else {
            return;
        };
        if !self.tuning_changed(Sha256::digest(content.as_bytes()).into()) {
            return;
        }
        let Ok(parsed) = toml::from_str::<DiskVpnTuningFile>(&content) else {
            return;
        };
        let Some(vpn) = parsed.vpn else {
            return;
        };
        if let Some(quic) = vpn.quic {
            if quic.validate().is_ok() {
                target.vpn.get_or_insert_with(Default::default).quic = quic;
            }
        }
        if let Some(tunnel) = vpn.tunnel {
            if tunnel.validate().is_ok() {
                target.vpn.get_or_insert_with(Default::default).tunnel = tunnel;
                if let Ok(mut cache) = self.tunnel_cache.write() {
                    *cache = tunnel;
                }
            }
        }
    }

    /// Reload `[vpn.quic]` and `[vpn.tunnel]` from `config.toml` if valid.
    /// Returns `true` when in-memory settings changed.
    pub async fn reload_vpn_tuning_from_disk(&self) -> bool {
        self.reload_vpn_tuning(false).await
    }

    async fn reload_vpn_tuning(&self, only_changed: bool) -> bool {
        let config_path = self.data_dir.join("config.toml");
        let Ok(content) = std::fs::read_to_string(&config_path) else {
            return false;
        };
        let digest = Sha256::digest(content.as_bytes()).into();
        if only_changed && !self.tuning_changed(digest) {
            return false;
        }
        let stamp = Some(digest);
        let parsed: DiskVpnTuningFile = match toml::from_str(&content) {
            Ok(v) => v,
            Err(err) => {
                self.record_invalid_disk_tuning(&config_path, stamp, &err.to_string());
                return false;
            }
        };
        let Some(vpn) = parsed.vpn else {
            self.record_tuning_stamp(stamp);
            return false;
        };
        if let Some(ref quic) = vpn.quic {
            if let Err(msg) = quic.validate() {
                self.record_invalid_disk_tuning(&config_path, stamp, msg);
                return false;
            }
        }
        if let Some(tunnel) = vpn.tunnel {
            if let Err(msg) = tunnel.validate() {
                self.record_invalid_disk_tuning(&config_path, stamp, msg);
                return false;
            }
        }
        let mut changed = false;
        let mut config = self.config.write().await;
        let entry = config.vpn.get_or_insert_with(Default::default);
        if let Some(quic) = vpn.quic {
            if entry.quic != quic {
                entry.quic = quic;
                changed = true;
            }
        }
        if let Some(tunnel) = vpn.tunnel {
            if entry.tunnel != tunnel {
                entry.tunnel = tunnel;
                if let Ok(mut cache) = self.tunnel_cache.write() {
                    *cache = tunnel;
                }
                changed = true;
            }
        }
        self.record_tuning_stamp(stamp);
        drop(config);
        if changed {
            tracing::info!(
                path = %config_path.display(),
                "[CONFIG] Hot-reloaded VPN QUIC/tunnel tuning from config.toml"
            );
        }
        changed
    }

    #[cfg(test)]
    pub(crate) fn expire_disk_tuning_poll_for_test(&self) {
        self.disk_tuning_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_checked = None;
    }

    async fn maybe_reload_vpn_tuning_from_disk(&self) {
        let should_reload = {
            let mut watch = self
                .disk_tuning_watch
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            if watch
                .last_checked
                .is_some_and(|t| now.duration_since(t) < DISK_TUNING_POLL_INTERVAL)
            {
                false
            } else {
                watch.last_checked = Some(now);
                true
            }
        };
        if should_reload {
            let _ = self.reload_vpn_tuning(true).await;
        }
    }

    /// Only copy the per-listener transport settings on the handshake path.
    pub async fn vpn_quic(&self) -> crate::VpnQuic {
        self.maybe_reload_vpn_tuning_from_disk().await;
        self.config
            .read()
            .await
            .vpn
            .as_ref()
            .map(|v| v.quic.clone())
            .unwrap_or_default()
    }

    /// Serialize QUIC and port updates under the same lock. Publish only after saving.
    pub async fn replace_vpn_quic(
        &self,
        expected: crate::VpnQuic,
        value: crate::VpnQuic,
    ) -> Result<bool> {
        value
            .validate()
            .map_err(|e| BifrostError::Config(e.into()))?;
        let mut config = self.config.write().await;
        if config
            .vpn
            .as_ref()
            .map(|v| v.quic.clone())
            .unwrap_or_default()
            != expected
        {
            return Ok(false);
        }
        let mut next = config.clone();
        next.vpn.get_or_insert_with(Default::default).quic = value;
        self.save_config_exact(&next)?;
        *config = next;
        Ok(true)
    }

    /// Copy the dynamically tunable tunnel parameters (hot-reloading config.toml when changed).
    pub async fn vpn_tunnel(&self) -> crate::TunnelTuning {
        self.maybe_reload_vpn_tuning_from_disk().await;
        self.config
            .read()
            .await
            .vpn
            .as_ref()
            .map(|v| v.tunnel)
            .unwrap_or_default()
    }

    /// Non-blocking snapshot of the latest tunnel tuning for synchronous hot paths.
    pub fn try_vpn_tunnel(&self) -> crate::TunnelTuning {
        self.tunnel_cache.read().map(|g| *g).unwrap_or_default()
    }

    /// Atomically replace `[vpn.tunnel]` settings with validation and persistence.
    pub async fn replace_vpn_tunnel(
        &self,
        expected: crate::TunnelTuning,
        value: crate::TunnelTuning,
    ) -> Result<bool> {
        value
            .validate()
            .map_err(|e| BifrostError::Config(e.into()))?;
        let mut config = self.config.write().await;
        if config.vpn.as_ref().map(|v| v.tunnel).unwrap_or_default() != expected {
            return Ok(false);
        }
        let mut next = config.clone();
        next.vpn.get_or_insert_with(Default::default).tunnel = value;
        self.save_config_exact(&next)?;
        if let Ok(mut cache) = self.tunnel_cache.write() {
            *cache = value;
        }
        *config = next;
        Ok(true)
    }

    pub async fn update_config<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce(&mut UnifiedConfig),
    {
        let mut config = self.config.write().await;
        let mut next = config.clone();
        self.merge_disk_vpn_tuning_if_modified(&mut next);
        f(&mut next);
        self.save_config_exact(&next)?;
        self.attribution
            .set_default(next.traffic.process_attribution);
        if let Some(vpn) = &next.vpn {
            if let Ok(mut cache) = self.tunnel_cache.write() {
                *cache = vpn.tunnel;
            }
        }
        *config = next;
        Ok(())
    }

    pub async fn update_tls_config(&self, update: TlsConfigUpdate) -> Result<TlsConfig> {
        let mut config = self.config.write().await;

        if let Some(enable) = update.enable_interception {
            config.tls.enable_interception = enable;
        }
        if let Some(exclude) = update.intercept_exclude {
            config.tls.intercept_exclude = exclude;
        }
        if let Some(include) = update.intercept_include {
            config.tls.intercept_include = include;
        }
        if let Some(app_exclude) = update.app_intercept_exclude {
            config.tls.app_intercept_exclude = app_exclude;
        }
        if let Some(app_include) = update.app_intercept_include {
            config.tls.app_intercept_include = app_include;
        }
        if let Some(ip_exclude) = update.ip_intercept_exclude {
            config.tls.ip_intercept_exclude = ip_exclude;
        }
        if let Some(ip_include) = update.ip_intercept_include {
            config.tls.ip_intercept_include = ip_include;
        }
        if let Some(unsafe_ssl) = update.unsafe_ssl {
            config.tls.unsafe_ssl = unsafe_ssl;
        }
        if let Some(disconnect) = update.disconnect_on_change {
            config.tls.disconnect_on_change = disconnect;
        }

        self.save_config(&mut config)?;

        let tls_config = config.tls.clone();
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::TlsConfigChanged(tls_config.clone()));

        Ok(tls_config)
    }

    pub async fn update_access_config(&self, update: AccessConfigUpdate) -> Result<()> {
        let mut config = self.config.write().await;
        let mut next_config = config.clone();

        if let Some(mode) = update.mode {
            next_config.access.mode = mode;
        }
        if let Some(whitelist) = update.whitelist {
            next_config.access.whitelist = whitelist;
        }
        if let Some(allow_lan) = update.allow_lan {
            next_config.access.allow_lan = allow_lan;
        }
        if let Some(userpass) = update.userpass {
            next_config.access.userpass = userpass;
        }

        self.save_config(&mut next_config)?;
        *config = next_config;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::AccessConfigChanged);

        Ok(())
    }

    pub async fn update_system_proxy_config(&self, update: SystemProxyConfigUpdate) -> Result<()> {
        self.update_system_proxy_config_with_snapshot(update)
            .await
            .map(|_| ())
    }

    /// Return this request's accepted intent while both writer locks are held.
    /// A later read could pair an older operation with a newer user's revision.
    pub async fn update_system_proxy_config_with_snapshot(
        &self,
        update: SystemProxyConfigUpdate,
    ) -> Result<crate::NewSystemProxyConfig> {
        let mut config = self.config.write().await;
        let mut next_config = config.clone();
        let _file_lock = lock_config_file(&self.data_dir)?;
        if let Some(persisted) =
            read_optional_system_proxy_config(&self.data_dir.join("config.toml"))?
        {
            next_config.system_proxy = persisted;
        }
        let next = &mut next_config.system_proxy;

        if update.enabled.is_some() || update.bypass.is_some() {
            next.intent_revision = next.intent_revision.checked_add(1).ok_or_else(|| {
                BifrostError::Config("System proxy intent revision exhausted".to_string())
            })?;
        }
        if let Some(enabled) = update.enabled {
            next.enabled = enabled;
        }
        if let Some(bypass) = update.bypass {
            next.bypass = bypass;
        }
        if let Some(auto_enable) = update.auto_enable {
            next.auto_enable = auto_enable;
        }
        if let Some(recovery_mode) = update.recovery_mode {
            next.recovery_mode = recovery_mode;
        }
        if let Some(recovery_grace_secs) = update.recovery_grace_secs {
            next.recovery_grace_secs = recovery_grace_secs.clamp(
                crate::MIN_SYSTEM_PROXY_RECOVERY_GRACE_SECS,
                crate::MAX_SYSTEM_PROXY_RECOVERY_GRACE_SECS,
            );
        }

        // Preserve any valid disk-edited VPN tuning when persisting unrelated system proxy changes.
        self.merge_disk_vpn_tuning_if_modified(&mut next_config);
        // A failed save must not publish uncommitted intent to runtime readers.
        Self::save_config_under_lock(
            &self.data_dir.join("config.toml"),
            &next_config,
            &self.data_dir,
        )?;
        self.record_disk_stamp();
        *config = next_config;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::SystemProxyConfigChanged);
        Ok(config.system_proxy.clone())
    }

    pub async fn update_tray_config(&self, update: TrayConfigUpdate) -> Result<TrayConfig> {
        let mut config = self.config.write().await;

        if let Some(enabled) = update.enabled {
            config.tray.enabled = enabled;
        }
        if let Some(show_system_stats) = update.show_system_stats {
            config.tray.show_system_stats = show_system_stats;
        }
        if let Some(items) = update.system_stats_items {
            if let Some(cpu) = items.cpu {
                config.tray.system_stats_items.cpu = cpu;
            }
            if let Some(memory) = items.memory {
                config.tray.system_stats_items.memory = memory;
            }
            if let Some(disk) = items.disk {
                config.tray.system_stats_items.disk = disk;
            }
            if let Some(upload) = items.upload {
                config.tray.system_stats_items.upload = upload;
            }
            if let Some(download) = items.download {
                config.tray.system_stats_items.download = download;
            }
        }

        self.save_config(&mut config)?;
        let tray_config = config.tray.clone();
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::TrayConfigChanged);

        Ok(tray_config)
    }

    pub async fn update_server_config(&self, update: ServerConfigUpdate) -> Result<ServerConfig> {
        let mut config = self.config.write().await;

        if let Some(timeout_secs) = update.timeout_secs {
            config.server.timeout_secs = timeout_secs;
        }
        if let Some(http1_max_header_size) = update.http1_max_header_size {
            config.server.http1_max_header_size = http1_max_header_size;
        }
        if let Some(http2_max_header_list_size) = update.http2_max_header_list_size {
            config.server.http2_max_header_list_size = http2_max_header_list_size;
        }
        if let Some(websocket_handshake_max_header_size) =
            update.websocket_handshake_max_header_size
        {
            config.server.websocket_handshake_max_header_size = websocket_handshake_max_header_size;
        }

        self.save_config(&mut config)?;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::ServerConfigChanged);

        Ok(config.server.clone())
    }

    pub async fn update_traffic_config(
        &self,
        update: TrafficConfigUpdate,
    ) -> Result<TrafficConfig> {
        let mut stored = self.config.write().await;
        let mut config = stored.clone();
        if let Some(mode) = update.process_attribution {
            config.traffic.process_attribution = mode;
        }

        if let Some(max_records) = update.max_records {
            if !(MIN_TRAFFIC_MAX_RECORDS..=MAX_TRAFFIC_MAX_RECORDS).contains(&max_records) {
                return Err(BifrostError::Config(format!(
                    "traffic.max_records must be between {} and {}",
                    MIN_TRAFFIC_MAX_RECORDS, MAX_TRAFFIC_MAX_RECORDS
                )));
            }
            config.traffic.max_records = max_records;
        }
        if let Some(max_db_size_bytes) = update.max_db_size_bytes {
            if !(MIN_TRAFFIC_MAX_DB_SIZE_BYTES..=MAX_TRAFFIC_MAX_DB_SIZE_BYTES)
                .contains(&max_db_size_bytes)
            {
                return Err(BifrostError::Config(format!(
                    "traffic.max_db_size_bytes must be between {} and {}",
                    MIN_TRAFFIC_MAX_DB_SIZE_BYTES, MAX_TRAFFIC_MAX_DB_SIZE_BYTES
                )));
            }
            config.traffic.max_db_size_bytes = max_db_size_bytes;
        }
        if let Some(max_body_memory_size) = update.max_body_memory_size {
            config.traffic.max_body_memory_size = max_body_memory_size;
        }
        if let Some(max_body_buffer_size) = update.max_body_buffer_size {
            config.traffic.max_body_buffer_size = max_body_buffer_size;
        }
        if let Some(max_body_probe_size) = update.max_body_probe_size {
            config.traffic.max_body_probe_size = max_body_probe_size;
        }
        if let Some(super_performance_mode) = update.super_performance_mode {
            config.traffic.super_performance_mode = super_performance_mode;
        }
        if let Some(binary_traffic_performance_mode) = update.binary_traffic_performance_mode {
            config.traffic.binary_traffic_performance_mode = binary_traffic_performance_mode;
        }
        if let Some(inject_bifrost_badge) = update.inject_bifrost_badge {
            config.traffic.inject_bifrost_badge = inject_bifrost_badge;
        }
        if let Some(file_retention_days) = update.file_retention_days {
            config.traffic.file_retention_days = file_retention_days;
        }
        if let Some(sse_stream_flush_bytes) = update.sse_stream_flush_bytes {
            config.traffic.sse_stream_flush_bytes = sse_stream_flush_bytes;
        }
        if let Some(sse_stream_flush_interval_ms) = update.sse_stream_flush_interval_ms {
            config.traffic.sse_stream_flush_interval_ms = sse_stream_flush_interval_ms;
        }
        if let Some(ws_payload_flush_bytes) = update.ws_payload_flush_bytes {
            config.traffic.ws_payload_flush_bytes = ws_payload_flush_bytes;
        }
        if let Some(ws_payload_flush_interval_ms) = update.ws_payload_flush_interval_ms {
            config.traffic.ws_payload_flush_interval_ms = ws_payload_flush_interval_ms;
        }
        if let Some(ws_payload_max_open_files) = update.ws_payload_max_open_files {
            config.traffic.ws_payload_max_open_files = ws_payload_max_open_files;
        }
        if let Some(breakpoint_timeout_ms) = update.breakpoint_timeout_ms {
            if !(MIN_BREAKPOINT_TIMEOUT_MS..=MAX_BREAKPOINT_TIMEOUT_MS)
                .contains(&breakpoint_timeout_ms)
            {
                return Err(BifrostError::Config(format!(
                    "traffic.breakpoint_timeout_ms must be between {} and {}",
                    MIN_BREAKPOINT_TIMEOUT_MS, MAX_BREAKPOINT_TIMEOUT_MS
                )));
            }
            config.traffic.breakpoint_timeout_ms = breakpoint_timeout_ms;
        }

        self.save_config(&mut config)?;
        self.attribution
            .set_default(config.traffic.process_attribution);
        *stored = config;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::TrafficConfigChanged);
        Ok(stored.traffic.clone())
    }

    pub async fn update_sandbox_config(
        &self,
        update: SandboxConfigUpdate,
    ) -> Result<SandboxConfig> {
        let mut config = self.config.write().await;

        if let Some(file) = update.file {
            if let Some(dir) = file.sandbox_dir {
                config.sandbox.file.sandbox_dir = dir;
            }
            if let Some(allowed) = file.allowed_dirs {
                config.sandbox.file.allowed_dirs = allowed;
            }
            if let Some(max_bytes) = file.max_bytes {
                config.sandbox.file.max_bytes = max_bytes;
            }
        }

        if let Some(net) = update.net {
            if let Some(enabled) = net.enabled {
                config.sandbox.net.enabled = enabled;
            }
            if let Some(allow_private_network) = net.allow_private_network {
                config.sandbox.net.allow_private_network = allow_private_network;
            }
            if let Some(timeout_ms) = net.timeout_ms {
                config.sandbox.net.timeout_ms = timeout_ms;
            }
            if let Some(max_request_bytes) = net.max_request_bytes {
                config.sandbox.net.max_request_bytes = max_request_bytes;
            }
            if let Some(max_response_bytes) = net.max_response_bytes {
                config.sandbox.net.max_response_bytes = max_response_bytes;
            }
        }

        if let Some(limits) = update.limits {
            if let Some(timeout_ms) = limits.timeout_ms {
                config.sandbox.limits.timeout_ms = timeout_ms;
            }
            if let Some(max_memory_bytes) = limits.max_memory_bytes {
                config.sandbox.limits.max_memory_bytes = max_memory_bytes;
            }
            if let Some(max_decode_input_bytes) = limits.max_decode_input_bytes {
                config.sandbox.limits.max_decode_input_bytes = max_decode_input_bytes;
            }
            if let Some(max_decompress_output_bytes) = limits.max_decompress_output_bytes {
                config.sandbox.limits.max_decompress_output_bytes = max_decompress_output_bytes;
            }
        }

        self.save_config(&mut config)?;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::SandboxConfigChanged);

        Ok(config.sandbox.clone())
    }

    pub async fn get_ui_config(&self) -> UiConfig {
        let config = self.config.read().await;
        config.ui.clone()
    }

    pub async fn update_ui_config(&self, update: UiConfigUpdate) -> Result<UiConfig> {
        let mut config = self.config.write().await;

        if let Some(pinned_filters) = update.pinned_filters {
            config.ui.pinned_filters = pinned_filters;
        }
        if let Some(filter_panel) = update.filter_panel {
            config.ui.filter_panel = filter_panel;
        }
        if let Some(detail_panel_collapsed) = update.detail_panel_collapsed {
            config.ui.detail_panel_collapsed = detail_panel_collapsed;
        }
        if let Some(rules_sort_mode) = update.rules_sort_mode {
            config.ui.rules_sort_mode = rules_sort_mode;
        }

        self.save_config(&mut config)?;

        Ok(config.ui.clone())
    }

    pub async fn update_sync_config(&self, update: SyncConfigUpdate) -> Result<SyncConfig> {
        let mut config = self.config.write().await;

        if let Some(enabled) = update.enabled {
            config.sync.enabled = enabled;
        }
        if let Some(auto_sync) = update.auto_sync {
            config.sync.auto_sync = auto_sync;
        }
        if let Some(remote_base_url) = update.remote_base_url {
            config.sync.remote_base_url = remote_base_url;
        }
        if let Some(probe_interval_secs) = update.probe_interval_secs {
            config.sync.probe_interval_secs = probe_interval_secs;
        }
        if let Some(connect_timeout_ms) = update.connect_timeout_ms {
            config.sync.connect_timeout_ms = connect_timeout_ms;
        }

        self.save_config(&mut config)?;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::SyncConfigChanged);
        Ok(config.sync.clone())
    }

    pub async fn save_rule(&self, rule: &RuleFile) -> Result<()> {
        let storage = self.rules_storage.write().await;
        storage.save(rule)?;
        let _ = self.change_notifier.send(ConfigChangeEvent::rules_changed(
            RulesChangeOrigin::LocalApi,
        ));
        Ok(())
    }

    pub async fn load_rule(&self, name: &str) -> Result<RuleFile> {
        let storage = self.rules_storage.read().await;
        storage.load(name)
    }

    pub async fn list_rules(&self) -> Result<Vec<String>> {
        let storage = self.rules_storage.read().await;
        storage.list()
    }

    pub async fn delete_rule(&self, name: &str) -> Result<()> {
        let storage = self.rules_storage.write().await;
        storage.delete(name)?;
        let _ = self.change_notifier.send(ConfigChangeEvent::rules_changed(
            RulesChangeOrigin::LocalApi,
        ));
        Ok(())
    }

    pub async fn load_all_rules(&self) -> Result<Vec<RuleFile>> {
        let storage = self.rules_storage.read().await;
        storage.load_all()
    }

    pub async fn load_enabled_rules(&self) -> Result<Vec<RuleFile>> {
        let storage = self.rules_storage.read().await;
        storage.load_enabled()
    }

    pub async fn set_rule_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        let storage = self.rules_storage.write().await;
        storage.set_enabled(name, enabled)?;
        let _ = self.change_notifier.send(ConfigChangeEvent::rules_changed(
            RulesChangeOrigin::LocalApi,
        ));
        Ok(())
    }

    pub async fn reorder_rules(&self, order: &[String]) -> Result<()> {
        let storage = self.rules_storage.write().await;
        storage.reorder(order)?;
        let _ = self.change_notifier.send(ConfigChangeEvent::rules_changed(
            RulesChangeOrigin::LocalApi,
        ));
        Ok(())
    }

    pub async fn rules_storage(&self) -> RulesStorage {
        self.rules_storage.read().await.clone()
    }

    pub async fn set_value(&self, key: &str, value: &str) -> Result<()> {
        let mut storage = self.values_storage.write().await;
        storage.set_value(key, value)?;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::ValuesChanged(key.to_string()));
        Ok(())
    }

    pub async fn get_value(&self, key: &str) -> Option<String> {
        let storage = self.values_storage.read().await;
        storage.get_value(key)
    }

    pub async fn list_values(&self) -> Vec<(String, String)> {
        use bifrost_core::ValueStore;
        let storage = self.values_storage.read().await;
        storage.list()
    }

    pub async fn delete_value(&self, key: &str) -> Result<()> {
        let mut storage = self.values_storage.write().await;
        storage.remove_value(key)?;
        let _ = self
            .change_notifier
            .send(ConfigChangeEvent::ValuesChanged(key.to_string()));
        Ok(())
    }

    pub async fn values_as_hashmap(&self) -> std::collections::HashMap<String, String> {
        use bifrost_core::ValueStore;
        let storage = self.values_storage.read().await;
        storage.as_hashmap()
    }

    pub async fn values_storage(&self) -> ValuesStorage {
        self.values_storage.read().await.clone()
    }

    pub async fn enable_rule_group(&self, name: &str) -> Result<()> {
        self.state_manager
            .update(|state| state.enable_group(name))
            .await?;
        let _ = self.change_notifier.send(ConfigChangeEvent::StateChanged);
        Ok(())
    }

    pub async fn disable_rule_group(&self, name: &str) -> Result<()> {
        self.state_manager
            .update(|state| state.disable_group(name))
            .await?;
        let _ = self.change_notifier.send(ConfigChangeEvent::StateChanged);
        Ok(())
    }

    pub async fn is_rule_group_enabled(&self, name: &str) -> bool {
        self.state_manager
            .read(|state| state.is_group_enabled(name))
    }

    pub async fn enabled_rule_groups(&self) -> Vec<String> {
        self.state_manager.read(|state| state.enabled_groups())
    }

    pub async fn userpass_last_connected_at(&self) -> std::collections::HashMap<String, u64> {
        self.state_manager
            .read(|state| state.userpass_last_connected_at().clone())
    }

    pub async fn record_userpass_last_connected_at(
        &self,
        username: &str,
        timestamp: u64,
    ) -> Result<()> {
        if self.state_manager.record(username, timestamp).await? {
            let _ = self.change_notifier.send(ConfigChangeEvent::StateChanged);
        }
        Ok(())
    }

    pub async fn replace_userpass_last_connected_at(
        &self,
        timestamps: std::collections::HashMap<String, u64>,
    ) -> Result<()> {
        self.state_manager
            .update(|state| state.replace_userpass_last_connected_at(timestamps))
            .await?;
        let _ = self.change_notifier.send(ConfigChangeEvent::StateChanged);
        Ok(())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ConfigChangeEvent> {
        self.change_notifier.subscribe()
    }

    #[allow(clippy::result_large_err)]
    pub fn notify(
        &self,
        event: ConfigChangeEvent,
    ) -> std::result::Result<usize, broadcast::error::SendError<ConfigChangeEvent>> {
        self.change_notifier.send(event)
    }

    fn expected_data_subdirs() -> &'static [&'static str] {
        &[
            "rules",
            "values",
            "certs",
            "traffic",
            "body_cache",
            "logs",
            "replay",
            "scripts",
            "scripts/request",
            "scripts/response",
            "scripts/decode",
            "scripts/parser",
            "scripts/_remote-cache",
            "scripts/_remote-cache/parser",
            "scripts/_sandbox",
        ]
    }

    fn init_data_dir(dir: &Path) -> Result<()> {
        let is_new = !dir.exists();
        std::fs::create_dir_all(dir)?;
        for subdir in Self::expected_data_subdirs() {
            std::fs::create_dir_all(dir.join(subdir))?;
        }
        if is_new {
            info!("Initialized data directory: {}", dir.display());
        }
        Ok(())
    }

    fn load_config_with_migration(data_dir: &Path) -> Result<UnifiedConfig> {
        let config_path = data_dir.join("config.toml");

        if !config_path.exists() {
            info!("Creating default configuration: {}", config_path.display());
            let default = UnifiedConfig::default_for_data_dir(data_dir);
            Self::save_config_to_file(&config_path, &default)?;
            return Ok(default);
        }

        const MAX_CONFIG_FILE_BYTES: u64 = 256 * 1024 * 1024;
        if let Ok(meta) = std::fs::metadata(&config_path) {
            if meta.len() > MAX_CONFIG_FILE_BYTES {
                return Err(BifrostError::Config(format!(
                    "config file too large ({} bytes)",
                    meta.len()
                )));
            }
        }

        let content = std::fs::read_to_string(&config_path)?;

        if let Ok(config) = toml::from_str::<UnifiedConfig>(&content) {
            return Ok(config.with_data_dir(data_dir));
        }

        if let Ok(legacy) = toml::from_str::<LegacyBifrostConfig>(&content) {
            info!("Detected legacy config format, migrating to new format...");
            let new_config = Self::migrate_from_legacy(&legacy, data_dir);

            let backup_path = data_dir.join("config.toml.bak");
            if let Err(e) = std::fs::copy(&config_path, &backup_path) {
                tracing::warn!("Failed to backup old config: {}", e);
            }

            Self::save_config_to_file(&config_path, &new_config)?;
            info!(
                "Config migrated successfully (backup: {})",
                backup_path.display()
            );

            return Ok(new_config);
        }

        Err(BifrostError::Config(
            "Failed to parse config.toml".to_string(),
        ))
    }

    fn migrate_from_legacy(legacy: &LegacyBifrostConfig, data_dir: &Path) -> UnifiedConfig {
        use crate::unified_config::*;

        UnifiedConfig {
            vpn: None,
            server: ServerConfig {
                socks5_auth: None,
                timeout_secs: 30,
                http1_max_header_size: 64 * 1024,
                http2_max_header_list_size: 256 * 1024,
                websocket_handshake_max_header_size: 64 * 1024,
            },
            tls: TlsConfig {
                enable_interception: legacy.enable_tls_interception,
                intercept_exclude: legacy.intercept_exclude.clone(),
                intercept_include: legacy.intercept_include.clone(),
                app_intercept_exclude: Vec::new(),
                app_intercept_include: Vec::new(),
                ip_intercept_exclude: Vec::new(),
                ip_intercept_include: Vec::new(),
                unsafe_ssl: false,
                disconnect_on_change: legacy.disconnect_on_config_change,
            },
            access: AccessConfig {
                mode: legacy
                    .access
                    .mode
                    .parse()
                    .unwrap_or(bifrost_core::AccessMode::LocalOnly),
                whitelist: legacy.access.whitelist.clone(),
                allow_lan: legacy.access.allow_lan,
                userpass: None,
            },
            proxy: ProxySettings::default(),
            tray: TrayConfig::default(),
            system_proxy: {
                let mut system_proxy = SystemProxyConfig {
                    intent_revision: 0,
                    enabled: legacy.system_proxy.enabled,
                    bypass: legacy.system_proxy.bypass.clone(),
                    auto_enable: false,
                    recovery_mode: crate::SystemProxyRecoveryMode::default(),
                    recovery_grace_secs: crate::MAX_SYSTEM_PROXY_RECOVERY_GRACE_SECS,
                };
                system_proxy.normalize_legacy_default_bypass();
                system_proxy
            },
            sync: SyncConfig::default(),
            traffic: TrafficConfig {
                max_records: legacy
                    .traffic
                    .max_records
                    .clamp(MIN_TRAFFIC_MAX_RECORDS, MAX_TRAFFIC_MAX_RECORDS),
                max_db_size_bytes: 2 * 1024 * 1024 * 1024,
                max_body_memory_size: legacy.traffic.max_body_memory_size,
                max_body_buffer_size: legacy.traffic.max_body_buffer_size,
                max_body_probe_size: 64 * 1024,
                super_performance_mode: legacy.traffic.super_performance_mode,
                process_attribution: Default::default(),
                binary_traffic_performance_mode: true,
                file_retention_days: legacy.traffic.file_retention_days,
                sse_stream_flush_bytes: legacy.traffic.sse_stream_flush_bytes,
                sse_stream_flush_interval_ms: legacy.traffic.sse_stream_flush_interval_ms,
                ws_payload_flush_bytes: legacy.traffic.ws_payload_flush_bytes,
                ws_payload_flush_interval_ms: legacy.traffic.ws_payload_flush_interval_ms,
                ws_payload_max_open_files: legacy.traffic.ws_payload_max_open_files,
                inject_bifrost_badge: true,
                breakpoint_timeout_ms: crate::DEFAULT_BREAKPOINT_TIMEOUT_MS,
            },
            sandbox: SandboxConfig::default(),
            paths: PathsConfig::for_data_dir(data_dir),
            ui: UiConfig::default(),
            keepawake: KeepAwakeConfig::default(),
        }
    }

    fn save_config(&self, config: &mut UnifiedConfig) -> Result<()> {
        self.merge_disk_vpn_tuning_if_modified(config);
        self.save_config_exact(config)
    }

    fn save_config_exact(&self, config: &UnifiedConfig) -> Result<()> {
        let config_path = self.data_dir.join("config.toml");
        let res = Self::save_config_to_file_for_data_dir(&config_path, config, &self.data_dir);
        if res.is_ok() {
            self.record_disk_stamp();
        }
        res
    }

    fn save_config_to_file(path: &Path, config: &UnifiedConfig) -> Result<()> {
        let data_dir = path.parent().unwrap_or_else(|| Path::new("."));
        Self::save_config_to_file_for_data_dir(path, config, data_dir)
    }

    fn save_config_to_file_for_data_dir(
        path: &Path,
        config: &UnifiedConfig,
        data_dir: &Path,
    ) -> Result<()> {
        let _file_lock = lock_config_file(data_dir)?;
        let mut config = config.clone();
        if let Some(persisted) = read_optional_system_proxy_config(path)? {
            if persisted.intent_revision > config.system_proxy.intent_revision {
                // Another process accepted a newer toggle. Unrelated settings
                // from this stale ConfigManager must not replace that intent.
                config.system_proxy = persisted;
            }
        }
        Self::save_config_under_lock(path, &config, data_dir)
    }

    fn save_config_under_lock(path: &Path, config: &UnifiedConfig, data_dir: &Path) -> Result<()> {
        let mut config = config.clone();
        Self::encrypt_userpass_secrets(data_dir, &mut config)?;
        let content =
            toml::to_string_pretty(&config).map_err(|e| BifrostError::Config(e.to_string()))?;
        replace_config_file(path, &content)?;
        Ok(())
    }

    fn encrypt_userpass_secrets(data_dir: &Path, config: &mut UnifiedConfig) -> Result<()> {
        let Some(userpass) = config.access.userpass.as_mut() else {
            return Ok(());
        };
        let key = LocalSecretKey::for_data_dir(data_dir)?;
        for account in &mut userpass.accounts {
            if let Some(password) = account.password.as_mut() {
                *password = key.encrypt_string(password)?;
            }
        }
        Ok(())
    }

    fn decrypt_userpass_secrets(data_dir: &Path, config: &mut UnifiedConfig) -> Result<()> {
        let Some(userpass) = config.access.userpass.as_mut() else {
            return Ok(());
        };
        let key = LocalSecretKey::for_data_dir(data_dir)?;
        for account in &mut userpass.accounts {
            if let Some(password) = account.password.as_mut() {
                *password = key.decrypt_string(password)?;
            }
        }
        Ok(())
    }
}

impl Clone for ConfigManager {
    fn clone(&self) -> Self {
        let config = futures::executor::block_on(async { self.config.read().await.clone() });
        let rules_storage =
            futures::executor::block_on(async { self.rules_storage.read().await.clone() });
        let values_storage =
            futures::executor::block_on(async { self.values_storage.read().await.clone() });

        let (change_notifier, _) = broadcast::channel(100);

        let tunnel = config.vpn.as_ref().map(|v| v.tunnel).unwrap_or_default();
        let stamp = Self::read_file_stamp(&self.data_dir.join("config.toml"));
        Self {
            data_dir: self.data_dir.clone(),
            attribution: Arc::new(crate::AttributionSettings::new(
                config.traffic.process_attribution,
            )),
            config: RwLock::new(config),
            tunnel_cache: std::sync::RwLock::new(tunnel),
            disk_tuning_watch: std::sync::Mutex::new(DiskTuningWatch {
                last_checked: Some(std::time::Instant::now()),
                last_stamp: stamp,
                last_invalid_stamp: None,
            }),
            rules_storage: RwLock::new(rules_storage),
            values_storage: RwLock::new(values_storage),
            state_manager: self.state_manager.clone(),
            change_notifier,
        }
    }
}

#[cfg(test)]
mod tests;
