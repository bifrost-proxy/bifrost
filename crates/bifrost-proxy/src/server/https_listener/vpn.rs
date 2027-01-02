use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_core::{UserPassAccountConfig, UserPassAuthConfig};
use bifrost_storage::{ListenerMode, SharedConfigManager, VpnConfig, VpnEnabled, VpnPorts};
use bifrost_vpn_control::{Control, ControlRequest, ControlState};
use boringtun::x25519::{PublicKey, StaticSecret};
use futures_util::{future::BoxFuture, FutureExt};
use rand::{rngs::SysRng, TryRng};
use std::{collections::BTreeMap, path::PathBuf};
use tokio::sync::mpsc;

#[derive(serde::Serialize, serde::Deserialize)]
struct Credentials {
    https_password: String,
    ss_password: String,
    trojan_password: String,
    hysteria2_password: String,
    tuic_users: BTreeMap<String, String>,
    wireguard_private_key: String,
    wireguard_public_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_private_key: Option<String>,
    client_public_key: String,
}
fn random() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(std::io::Error::other)?;
    Ok(bytes)
}
fn pair() -> Result<(String, String)> {
    let key = StaticSecret::from(random()?);
    Ok((
        STANDARD.encode(key.to_bytes()),
        STANDARD.encode(PublicKey::from(&key).as_bytes()),
    ))
}

impl Credentials {
    fn load(root: &Path) -> Result<Self> {
        let dir = root.join("vpn");
        let path = dir.join("credentials.json");
        if !path.try_exists()? {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(&dir)?;
            let password = || {
                random().map(|bytes| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
            };
            let (wireguard_private_key, wireguard_public_key) = pair()?;
            let (private, client_public_key) = pair()?;
            let creds = Self {
                https_password: password()?,
                ss_password: format!(
                    "{}:{}",
                    STANDARD.encode(random()?),
                    STANDARD.encode(random()?)
                ),
                trojan_password: password()?,
                hysteria2_password: password()?,
                tuic_users: BTreeMap::from([(uuid::Uuid::new_v4().to_string(), password()?)]),
                wireguard_private_key,
                wireguard_public_key,
                client_private_key: Some(private),
                client_public_key,
            };
            let mut file = tempfile::NamedTempFile::new_in(&dir)?;
            serde_json::to_writer_pretty(&mut file, &creds).map_err(std::io::Error::other)?;
            file.as_file().sync_all()?;
            if let Err(e) = file.persist_noclobber(&path) {
                if e.error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e.error.into());
                }
            }
        }
        let invalid = || {
            BifrostError::Config(
                "Invalid vpn/credentials.json (expected a private, owner-only file)".into(),
            )
        };
        let meta = path.symlink_metadata()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(invalid());
            }
        }
        if !meta.is_file() {
            return Err(invalid());
        }
        let creds: Self = serde_json::from_slice(&std::fs::read(path)?).map_err(|_| invalid())?;
        if creds.https_password.trim().is_empty() {
            return Err(invalid());
        }
        Ok(creds)
    }
}

pub struct VpnProfile {
    pub mode: ListenerMode,
    dir: PathBuf,
    config: VpnConfig,
    enabled: VpnEnabled,
    persist_on_startup: bool,
    creds: Option<Credentials>,
}

fn env(key: &str) -> Option<String> {
    std::env::var_os(key).map(|s| s.into_string().unwrap_or_default())
}

impl VpnProfile {
    pub fn new(dir: &Path, mode: ListenerMode, config: VpnConfig) -> Result<Self> {
        Self::validate(mode, config.ports)?;
        let creds = Credentials::load(dir)?;
        let cli_enabled = if mode == ListenerMode::Vpn {
            VpnEnabled::all()
        } else {
            VpnEnabled::https_only()
        };
        let enabled = cli_enabled.merge(config.enabled);
        Ok(Self {
            dir: dir.into(),
            mode,
            config,
            enabled,
            persist_on_startup: true,
            creds: Some(creds),
        })
    }

    pub fn managed_idle(dir: &Path, config: VpnConfig) -> Result<Self> {
        let enabled = config.enabled;
        let creds = if enabled.any() {
            config
                .ports
                .validate_selected(enabled, None)
                .map_err(|e| BifrostError::Config(e.into()))?;
            Some(Credentials::load(dir)?)
        } else {
            None
        };
        Ok(Self {
            dir: dir.into(),
            mode: enabled.effective_mode().unwrap_or(ListenerMode::Vpn),
            config,
            enabled,
            persist_on_startup: false,
            creds,
        })
    }

    fn ensure_creds(&mut self) -> Result<&Credentials> {
        if self.creds.is_none() {
            self.creds = Some(Credentials::load(&self.dir)?);
        }
        Ok(self.creds.as_ref().expect("credentials initialized"))
    }

    pub fn proxy_auth(&self) -> UserPassAuthConfig {
        let password = self
            .creds
            .as_ref()
            .map(|c| c.https_password.clone())
            .unwrap_or_default();
        UserPassAuthConfig {
            enabled: true,
            loopback_requires_auth: false,
            accounts: vec![UserPassAccountConfig {
                username: "vpn".into(),
                password: Some(password),
                enabled: true,
            }],
        }
    }

    fn validate(mode: ListenerMode, ports: VpnPorts) -> Result<()> {
        if mode == ListenerMode::Vpn {
            ports
                .validate()
                .map_err(|e| BifrostError::Config(e.into()))?;
        } else if ports.https_port == 0 {
            return Err(BifrostError::Config("Invalid HTTPS port".into()));
        }
        Ok(())
    }

    fn active(&self, name: &str) -> bool {
        self.enabled.is_enabled(name)
    }

    fn setting(&self, key: &str) -> Option<String> {
        let c = self.creds.as_ref()?;
        env(key).or_else(|| {
            Some(match key {
                "BIFROST_SS_METHOD" => "2022-blake3-aes-256-gcm".into(),
                "BIFROST_SS_PASSWORD" => c.ss_password.split_once(':')?.0.into(),
                "BIFROST_SS_USERS" if env("BIFROST_SS_PASSWORD").is_none() => {
                    let (_, user) = c.ss_password.split_once(':')?;
                    serde_json::to_string(&BTreeMap::from([("vpn", user)])).ok()?
                }
                "BIFROST_TROJAN_PASSWORD" if env("BIFROST_TROJAN_USERS").is_none() => {
                    c.trojan_password.clone()
                }
                "BIFROST_HYSTERIA2_PASSWORD" if env("BIFROST_HYSTERIA2_USERS").is_none() => {
                    c.hysteria2_password.clone()
                }
                "BIFROST_TUIC_USERS" => serde_json::to_string(&c.tuic_users).ok()?,
                "BIFROST_WIREGUARD_PRIVATE_KEY" => c.wireguard_private_key.clone(),
                "BIFROST_WIREGUARD_PEER_PUBLIC_KEY" => c.client_public_key.clone(),
                "BIFROST_WIREGUARD_PEER_IPS" => "10.31.0.2".into(),
                key if key.ends_with("_NAME") => self.config.server_name.clone(),
                _ => return None,
            })
        })
    }

    async fn bind(
        &self,
        name: &str,
        port: u16,
        quic_tuning: bifrost_storage::VpnQuic,
    ) -> Result<ExtraListeners> {
        let prefix = format!("BIFROST_{name}_");
        let listen = format!("{prefix}LISTEN");
        if env(&listen).is_some() {
            return Err(BifrostError::Config(format!(
                "Remove {listen} before using managed listeners"
            )));
        }
        ExtraListeners::load_with_quic(&self.dir, quic_tuning, |key| {
            if key == listen {
                Some(SocketAddr::new(self.config.bind, port).to_string())
            } else if key.starts_with(&prefix) {
                self.setting(key)
            } else {
                None
            }
        })
        .await
    }
}

type Bound = BTreeMap<&'static str, ExtraListeners>;
type Tasks<'a> = BTreeMap<&'static str, BoxFuture<'a, Result<()>>>;

pub(super) struct Managed {
    profile: VpnProfile,
    bound: Bound,
    private_network: wireguard::private_network::NetworkSlot,
    cm: SharedConfigManager,
    control_state: ControlState,
    rx: mpsc::Receiver<ControlRequest>,
}

impl ExtraListeners {
    pub async fn bind_profile(
        dir: &Path,
        profile: Option<VpnProfile>,
        state: &AdminState,
    ) -> Result<Option<Self>> {
        let quic_tuning = if let Some(cm) = &state.config_manager {
            crate::proxy::encrypted::tunnels::quic_client::register_config_manager(cm);
            let tuning = cm.vpn_quic().await;
            tuning
                .validate()
                .map_err(|e| BifrostError::Config(e.into()))?;
            tuning
        } else {
            bifrost_storage::VpnQuic::default()
        };
        let profile = match profile {
            Some(profile) => profile,
            None => {
                let Some(cm) = &state.config_manager else {
                    let extra = Self::bind(dir).await?;
                    if let Some(listener) = &extra {
                        Self::reserve_startup_namespace(state, listener, None)?;
                    }
                    return Ok(extra);
                };
                let stored = cm.config().await.vpn.unwrap_or_default();
                VpnProfile::managed_idle(dir, stored)?
            }
        };
        let mut extra = Self::load_with_quic(dir, quic_tuning.clone(), |key| {
            if key
                .strip_prefix("BIFROST_")
                .and_then(|s| s.strip_suffix("_LISTEN"))
                .is_some_and(|name| {
                    profile
                        .config
                        .ports
                        .entries()
                        .iter()
                        .any(|(n, _)| name == *n && profile.active(name))
                })
            {
                None
            } else {
                env(key)
            }
        })
        .await?;
        let mut bound = Bound::new();
        for (name, port) in profile.config.ports.entries() {
            if profile.active(name) {
                bound.insert(name, profile.bind(name, port, quic_tuning.clone()).await?);
            }
        }
        // The CLI starts ordinary listeners immediately after bind_profile.
        // Reservation must be durable before returning; no listener future can
        // be polled on a non-reserved first private-network startup.
        Self::reserve_startup_namespace(state, &extra, Some(&bound))?;
        let cm = state
            .config_manager
            .clone()
            .ok_or_else(|| BifrostError::Config("Missing ConfigManager".into()))?;
        let (tx, rx) = mpsc::channel(8);
        let (control, control_state) = Control::new(profile.enabled, tx);
        state
            .vpn
            .set(control)
            .map_err(|_| BifrostError::Config("Duplicate VPN controller".into()))?;
        extra.managed = Some(Box::new(Managed {
            profile,
            bound,
            private_network: wireguard::private_network::NetworkSlot::default(),
            cm,
            control_state,
            rx,
        }));
        Ok(Some(extra))
    }

    fn reserve_startup_namespace(
        state: &AdminState,
        extra: &Self,
        bound: Option<&Bound>,
    ) -> Result<()> {
        let private = |listener: &Self| {
            listener
                .wireguard
                .as_ref()
                .is_some_and(|wg| wg.private_network_requires_startup_reservation())
        };
        if private(extra) || bound.is_some_and(|listeners| listeners.values().any(private)) {
            state
                .policies
                .reserve_private_network_namespace()
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    }

    fn ensure_live_private_namespace(state: &AdminState, listener: &Self) -> Result<()> {
        if listener
            .wireguard
            .as_ref()
            .is_some_and(|wg| wg.private_network_requires_startup_reservation())
            && !state.policies.devices.private_network_reserved()
        {
            return Err(BifrostError::Config(
                "First private network initialization requires startup reservation; restart with the WireGuard ACL configured".into(),
            ));
        }
        Ok(())
    }

    pub async fn persist_profile(&self) -> Result<()> {
        if let Some(m) = &self.managed {
            if m.profile.persist_on_startup {
                m.cm.update_config(|c| c.vpn = Some(m.profile.config.clone()))
                    .await?;
            }
        }
        Ok(())
    }
}

impl Managed {
    async fn ensure_https_proxy_auth(&mut self, server: &ProxyServer) -> Result<()> {
        self.profile.ensure_creds()?;
        let ac = server.access_control().read().await;
        if !ac.has_userpass_auth() {
            ac.set_userpass_config(Some(self.profile.proxy_auth()));
        }
        Ok(())
    }

    fn sync_control_state(&self) {
        self.control_state.set_enabled(self.profile.enabled);
    }

    async fn advance_task<'a>(tasks: &mut Tasks<'a>, name: &'static str) -> Result<()> {
        if let Some(task) = tasks.get_mut(name) {
            let early = std::future::poll_fn(|cx| match task.as_mut().poll(cx) {
                std::task::Poll::Ready(result) => std::task::Poll::Ready(Some(result)),
                std::task::Poll::Pending => std::task::Poll::Ready(None),
            })
            .await;
            if let Some(result) = early {
                tasks.remove(name);
                result?;
            }
        }
        Ok(())
    }

    async fn change<'a>(
        &mut self,
        server: &'a ProxyServer,
        tasks: &mut Tasks<'a>,
        expected: VpnPorts,
        ports: VpnPorts,
    ) -> Result<()> {
        let p = &mut self.profile;
        if expected != p.config.ports {
            return Err(BifrostError::Config(
                "Ports changed. Reload settings".into(),
            ));
        }
        let mode = p
            .enabled
            .effective_mode()
            .ok_or_else(|| BifrostError::Config("No active listeners".into()))?;
        VpnProfile::validate(mode, ports)?;
        let state = server
            .admin_state()
            .expect("managed server has admin state");
        let quic_tuning = self.cm.vpn_quic().await;
        let mut certs = state.proxy_certificates.read().clone();
        let mut staged = Bound::new();
        for ((name, port), (_, old)) in ports.entries().into_iter().zip(expected.entries()) {
            if port == old {
                continue;
            }
            if !p.active(name) {
                return Err(BifrostError::Config("Inactive listener".into()));
            }
            let next = p
                .bind(name, port, quic_tuning.clone())
                .await
                .map_err(|_| BifrostError::Config(format!("Cannot bind {name} port {port}")))?;
            ExtraListeners::ensure_live_private_namespace(state, &next)?;
            certs.retain(|c| !c.protocol.eq_ignore_ascii_case(name));
            certs.extend(next.certificates()?);
            staged.insert(name, next);
        }
        // QUIC tuning can change independently while these sockets are staged.
        self.cm
            .update_config(|c| c.vpn.get_or_insert_with(|| p.config.clone()).ports = ports)
            .await?;
        p.config.ports = ports;
        for (name, listener) in staged {
            tasks.insert(
                name,
                listener
                    .serve_bound(server, self.private_network.clone())
                    .boxed(),
            );
            Self::advance_task(tasks, name).await?;
        }
        *state.proxy_certificates.write() = certs;
        Ok(())
    }

    async fn update_single<'a>(
        &mut self,
        server: &'a ProxyServer,
        tasks: &mut Tasks<'a>,
        protocol: String,
        enabled: Option<bool>,
        port: Option<u16>,
    ) -> Result<()> {
        let proto_lower = protocol.to_ascii_lowercase();
        let canonical_name: &'static str = match proto_lower.as_str() {
            "https" => "HTTPS",
            "ss" => "SS",
            "trojan" => "TROJAN",
            "hysteria2" => "HYSTERIA2",
            "tuic" => "TUIC",
            "wireguard" => "WIREGUARD",
            _ => return Err(BifrostError::Config("Unknown protocol".into())),
        };
        let env_key = format!("BIFROST_{canonical_name}_LISTEN");
        if env(&env_key).is_some() {
            return Err(BifrostError::Config(format!(
                "Remove {env_key} before using managed listeners"
            )));
        }

        let state = server
            .admin_state()
            .expect("managed server has admin state");
        let was_enabled = self.profile.enabled.is_enabled(canonical_name);
        let old_port = self
            .profile
            .config
            .ports
            .get(canonical_name)
            .unwrap_or_default();
        let next_enabled = enabled.unwrap_or(was_enabled);
        let next_port = port.unwrap_or(old_port);
        if next_port == 0 {
            return Err(BifrostError::Config(
                "Port must be between 1 and 65535".into(),
            ));
        }

        let mut next_ports = self.profile.config.ports;
        next_ports.set(canonical_name, next_port);
        let mut next_enabled_set = self.profile.enabled;
        next_enabled_set.set_enabled(canonical_name, next_enabled);
        next_ports
            .validate_selected(next_enabled_set, Some(state.port()))
            .map_err(|e| BifrostError::Config(e.into()))?;

        let quic_tuning = self.cm.vpn_quic().await;
        let mut certs = state.proxy_certificates.read().clone();
        let staged = if next_enabled && (!was_enabled || next_port != old_port) {
            self.profile.ensure_creds()?;
            if canonical_name == "HTTPS" {
                self.ensure_https_proxy_auth(server).await?;
            }
            let next = self
                .profile
                .bind(canonical_name, next_port, quic_tuning)
                .await
                .map_err(|_| {
                    BifrostError::Config(format!("Cannot bind {canonical_name} port {next_port}"))
                })?;
            ExtraListeners::ensure_live_private_namespace(state, &next)?;
            certs.retain(|c| !c.protocol.eq_ignore_ascii_case(canonical_name));
            certs.extend(next.certificates()?);
            Some(next)
        } else {
            if !next_enabled {
                certs.retain(|c| !c.protocol.eq_ignore_ascii_case(canonical_name));
            }
            None
        };

        self.cm
            .update_config(|c| {
                let vpn = c.vpn.get_or_insert_with(|| self.profile.config.clone());
                vpn.ports = next_ports;
                vpn.enabled.set_enabled(canonical_name, next_enabled);
            })
            .await?;
        self.profile.config.ports = next_ports;
        self.profile
            .config
            .enabled
            .set_enabled(canonical_name, next_enabled);
        self.profile.enabled = next_enabled_set;
        if let Some(mode) = next_enabled_set.effective_mode() {
            self.profile.mode = mode;
        }
        self.sync_control_state();

        if !next_enabled {
            tasks.remove(canonical_name);
            state.policies.devices.detach(&proto_lower);
        } else if let Some(listener) = staged {
            tasks.insert(
                canonical_name,
                listener
                    .serve_bound(server, self.private_network.clone())
                    .boxed(),
            );
            Self::advance_task(tasks, canonical_name).await?;
        }
        *state.proxy_certificates.write() = certs;
        Ok(())
    }

    pub(super) async fn serve(mut self, extra: ExtraListeners, server: &ProxyServer) -> Result<()> {
        if self.profile.enabled.https {
            self.ensure_https_proxy_auth(server).await?;
        }
        let mut tasks = Tasks::new();
        let mut certs = extra.certificates()?;
        for (name, listener) in std::mem::take(&mut self.bound) {
            certs.extend(listener.certificates()?);
            tasks.insert(
                name,
                listener
                    .serve_bound(server, self.private_network.clone())
                    .boxed(),
            );
        }
        *server
            .admin_state()
            .expect("managed server has admin state")
            .proxy_certificates
            .write() = certs;
        tasks.insert(
            "static",
            extra
                .serve_bound(server, self.private_network.clone())
                .boxed(),
        );
        // Ensure WireGuard (managed or static) publishes its active PrivateNetwork
        // into the shared slot before other protocol listeners accept connections.
        for name in ["WIREGUARD", "static"] {
            if tasks.contains_key(name) {
                Self::advance_task(&mut tasks, name).await?;
            }
        }
        loop {
            tokio::select! {
                result = std::future::poll_fn(|cx| {
                    for task in tasks.values_mut() {
                        if let std::task::Poll::Ready(r) = task.as_mut().poll(cx) {
                            return std::task::Poll::Ready(r);
                        }
                    }
                    std::task::Poll::Pending
                }) => return result,
                Some(req) = self.rx.recv() => {
                    match req {
                        ControlRequest::RebindAll { expected, ports, reply } => {
                            let result = self.change(server, &mut tasks, expected, ports)
                                .await
                                .map_err(|e| e.to_string());
                            let _ = reply.send(result);
                        }
                        ControlRequest::UpdateSingle { protocol, enabled, port, reply } => {
                            let result = self
                                .update_single(server, &mut tasks, protocol, enabled, port)
                                .await
                                .map_err(|e| e.to_string());
                            let _ = reply.send(result);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_storage::ConfigManager;
    use std::net::{TcpListener, UdpSocket};
    fn ports() -> VpnPorts {
        let mut reservations = vec![];
        let mut free = || loop {
            let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = tcp.local_addr().unwrap();
            if let Ok(udp) = UdpSocket::bind(addr) {
                reservations.push((tcp, udp));
                break addr.port();
            }
        };
        VpnPorts {
            https_port: free(),
            ss_port: free(),
            trojan_port: free(),
            hysteria2_port: free(),
            tuic_port: free(),
            wireguard_port: free(),
        }
    }
    #[tokio::test]
    async fn startup_preflight_persists_namespace_before_any_listener_is_polled() {
        for managed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut state = AdminState::new(0);
            state.policies = Arc::new(bifrost_policy::policy::Center::open(dir.path()));
            let key = StaticSecret::from([31; 32]);
            let peer = StaticSecret::from([41; 32]);
            let encode = |value: &[u8]| STANDARD.encode(value);
            let listeners = |private: bool| {
                let dir = dir.path();
                let key = encode(&key.to_bytes());
                let peer = encode(PublicKey::from(&peer).as_bytes());
                async move {
                    ExtraListeners::load(dir, |name| match name {
                        "BIFROST_WIREGUARD_LISTEN" => Some("127.0.0.1:0".into()),
                        "BIFROST_WIREGUARD_PRIVATE_KEY" => Some(key.clone()),
                        "BIFROST_WIREGUARD_PEER_PUBLIC_KEY" => Some(peer.clone()),
                        "BIFROST_WIREGUARD_PEER_IPS" => Some("10.31.0.2".into()),
                        "BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL" if private => {
                            Some(r#"{"rules":[]}"#.into())
                        }
                        _ => None,
                    })
                    .await
                    .unwrap()
                }
            };
            let ordinary = listeners(false).await;
            ExtraListeners::reserve_startup_namespace(&state, &ordinary, None).unwrap();
            assert!(!state.policies.devices.private_network_reserved());
            drop(ordinary);

            let private_listener = listeners(true).await;
            assert!(
                ExtraListeners::ensure_live_private_namespace(&state, &private_listener).is_err()
            );
            let empty = ExtraListeners::default();
            let mut bound = Bound::new();
            if managed {
                bound.insert("WIREGUARD", private_listener);
                ExtraListeners::reserve_startup_namespace(&state, &empty, Some(&bound)).unwrap();
            } else {
                ExtraListeners::reserve_startup_namespace(&state, &private_listener, None).unwrap();
            }

            // No serve() call or accepted packet yet; namespace is already
            // guarded and another process reopening storage sees the latch.
            assert!(state.policies.devices.private_network_reserved());
            let initialized_listener = listeners(true).await;
            ExtraListeners::ensure_live_private_namespace(&state, &initialized_listener).unwrap();
            assert!(bifrost_policy::policy::Center::open(dir.path())
                .devices
                .private_network_reserved());
        }
    }

    async fn change(
        state: &AdminState,
        expected: VpnPorts,
        ports: VpnPorts,
    ) -> std::result::Result<(), String> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        state
            .vpn
            .get()
            .unwrap()
            .tx
            .send(ControlRequest::RebindAll {
                expected,
                ports,
                reply,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .unwrap()
            .unwrap()
    }

    async fn update_single(
        state: &AdminState,
        protocol: &str,
        enabled: Option<bool>,
        port: Option<u16>,
    ) -> std::result::Result<(), String> {
        let (reply, rx) = tokio::sync::oneshot::channel();
        state
            .vpn
            .get()
            .unwrap()
            .tx
            .send(ControlRequest::UpdateSingle {
                protocol: protocol.to_string(),
                enabled,
                port,
                reply,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), rx)
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn managed_idle_supports_lazy_enable_rebind_conflict_rollback_and_disable() {
        crate::ensure_crypto_provider();
        let dir = tempfile::tempdir().unwrap();
        let cm = Arc::new(ConfigManager::new(dir.path().into()).unwrap());
        cm.update_config(|c| {
            c.vpn = Some(VpnConfig {
                bind: "127.0.0.1".parse().unwrap(),
                ..Default::default()
            });
        })
        .await
        .unwrap();
        let mut state = AdminState::new(19112);
        state.config_manager = Some(cm.clone());
        let state = Arc::new(state);

        let extra = ExtraListeners::bind_profile(dir.path(), None, &state)
            .await
            .unwrap()
            .unwrap();
        extra.persist_profile().await.unwrap();
        assert!(!dir.path().join("vpn/credentials.json").exists());
        assert_eq!(state.vpn.get().unwrap().current_mode(), None);

        let server = ProxyServer::new(Default::default()).with_admin_state_shared(state.clone());
        let access_control = server.access_control().clone();
        let handle = tokio::spawn(async move { extra.serve(&server).await });

        let p = ports();
        assert!(
            update_single(&state, "unknown", Some(true), Some(p.https_port))
                .await
                .is_err()
        );
        assert!(update_single(&state, "https", Some(true), Some(0))
            .await
            .is_err());

        // Edit port while stopped: saves without binding or generating credentials.
        update_single(&state, "tuic", None, Some(p.tuic_port))
            .await
            .unwrap();
        assert!(!dir.path().join("vpn/credentials.json").exists());
        assert_eq!(cm.config().await.vpn.unwrap().ports.tuic_port, p.tuic_port);

        // Turn HTTPS ON lazily generates credentials, installs userpass auth, and binds socket.
        update_single(&state, "https", Some(true), Some(p.https_port))
            .await
            .unwrap();
        assert!(state.vpn_listeners.has_port(p.https_port));
        assert!(dir.path().join("vpn/credentials.json").exists());
        assert!(access_control.read().await.has_userpass_auth());
        assert_eq!(
            state.vpn.get().unwrap().current_mode(),
            Some(ListenerMode::Https)
        );
        assert!(TcpListener::bind(("127.0.0.1", p.https_port)).is_err());

        // Port collision against occupied socket fails cleanly and preserves current listener.
        let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
        let occupied_port = occupied.local_addr().unwrap().port();
        assert!(
            update_single(&state, "https", Some(true), Some(occupied_port))
                .await
                .is_err()
        );
        assert!(TcpListener::bind(("127.0.0.1", p.https_port)).is_err());
        drop(occupied);

        // Turn TUIC ON switches live mode to Vpn.
        update_single(&state, "tuic", Some(true), Some(p.tuic_port))
            .await
            .unwrap();
        assert_eq!(
            state.vpn.get().unwrap().current_mode(),
            Some(ListenerMode::Vpn)
        );
        assert!(cm.config().await.vpn.unwrap().enabled.tuic);

        // Turn TUIC and HTTPS OFF closes sockets, detaches devices, and resets mode to None.
        update_single(&state, "tuic", Some(false), None)
            .await
            .unwrap();
        update_single(&state, "https", Some(false), None)
            .await
            .unwrap();
        assert_eq!(state.vpn.get().unwrap().current_mode(), None);
        assert!(TcpListener::bind(("127.0.0.1", p.https_port)).is_ok());
        assert!(state.proxy_certificates.read().is_empty());
        assert!(!cm.config().await.vpn.unwrap().enabled.https);
        assert!(!cm.config().await.vpn.unwrap().enabled.tuic);

        handle.abort();
        let _ = handle.await;
    }
    #[test]
    fn vpn_credentials_are_stable_private_and_never_reset_on_read_error() {
        let dir = tempfile::tempdir().unwrap();
        let profile = VpnProfile::new(dir.path(), ListenerMode::Vpn, VpnConfig::default()).unwrap();
        let second =
            VpnProfile::new(dir.path(), ListenerMode::Https, VpnConfig::default()).unwrap();
        assert!(profile.proxy_auth().enabled);
        assert!(profile.proxy_auth() == second.proxy_auth());
        let path = dir.path().join("vpn/credentials.json");
        std::fs::write(&path, b"broken").unwrap();
        assert!(Credentials::load(dir.path()).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(Credentials::load(dir.path()).is_err());
        }
        assert!(VpnProfile::validate(
            ListenerMode::Https,
            VpnPorts {
                https_port: 0,
                ..Default::default()
            }
        )
        .is_err());
    }
    #[tokio::test]
    async fn vpn_managed_listeners_commit_only_after_all_binds_succeed() {
        crate::ensure_crypto_provider();
        for mode in [ListenerMode::Vpn, ListenerMode::Https] {
            let dir = tempfile::tempdir().unwrap();
            let cm = Arc::new(ConfigManager::new(dir.path().into()).unwrap());
            let mut state = AdminState::new(19111);
            state.config_manager = Some(cm.clone());
            let state = Arc::new(state);
            let old = ports();
            let config = VpnConfig {
                ports: old,
                bind: "127.0.0.1".parse().unwrap(),
                ..Default::default()
            };
            let profile = VpnProfile::new(dir.path(), mode, config).unwrap();
            let extra = ExtraListeners::bind_profile(dir.path(), Some(profile), &state)
                .await
                .unwrap()
                .unwrap();
            extra.persist_profile().await.unwrap();
            let server =
                ProxyServer::new(Default::default()).with_admin_state_shared(state.clone());
            let handle = tokio::spawn(async move { extra.serve(&server).await });
            let mut next = ports();
            if mode == ListenerMode::Https {
                assert!(change(&state, old, next).await.is_err());
                next = VpnPorts {
                    https_port: next.https_port,
                    ..old
                };
            } else {
                let occupied = UdpSocket::bind(("127.0.0.1", next.wireguard_port)).unwrap();
                assert!(change(&state, old, next).await.is_err());
                assert_eq!(cm.config().await.vpn.unwrap().ports, old);
                assert!(TcpListener::bind(("127.0.0.1", next.https_port)).is_ok());
                drop(occupied);
            }
            assert!(TcpListener::bind(("127.0.0.1", old.https_port)).is_err());
            change(&state, old, next).await.unwrap();
            assert!(change(&state, old, next).await.is_err());
            assert!(TcpListener::bind(("127.0.0.1", old.https_port)).is_ok());
            assert!(TcpListener::bind(("127.0.0.1", next.https_port)).is_err());
            let reloaded = ConfigManager::new(dir.path().into()).unwrap();
            assert_eq!(reloaded.config().await.vpn.unwrap().ports, next);
            assert_eq!(
                state.proxy_certificates.read().len(),
                if mode == ListenerMode::Vpn { 4 } else { 1 }
            );
            handle.abort();
            let _ = handle.await;
        }
    }

    #[tokio::test]
    async fn managed_vpn_shares_active_wireguard_private_network_across_protocols_and_lifecycle() {
        use bifrost_policy::policy::devices::{PrivateNetworkPolicySpec, PrivateRule};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        crate::ensure_crypto_provider();
        let dir = tempfile::tempdir().unwrap();
        let wg_source_id = "00000000-0000-0000-0000-000000000011";
        let wg_target_id = "00000000-0000-0000-0000-000000000012";
        let ss_id = "00000000-0000-0000-0000-000000000013";
        let wg_target_ip = "10.77.0.3";
        let ss_user_secret = STANDARD.encode([77u8; 32]);
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(&serde_json::json!({
                "revision": 1,
                "rows": {
                    (wg_source_id): {
                        "protocol": "wireguard",
                        "name": "wg-source",
                        "target": "auto",
                        "enabled": true,
                        "secret": STANDARD.encode([51u8; 32]),
                        "feed_secret": null,
                        "address": "10.77.0.2"
                    },
                    (wg_target_id): {
                        "protocol": "wireguard",
                        "name": "wg-target",
                        "target": "auto",
                        "enabled": true,
                        "secret": STANDARD.encode([52u8; 32]),
                        "feed_secret": null,
                        "address": wg_target_ip
                    },
                    (ss_id): {
                        "protocol": "ss",
                        "name": "ss-bridge",
                        "target": "auto",
                        "enabled": true,
                        "secret": ss_user_secret,
                        "feed_secret": null,
                        "address": null
                    }
                },
                "private_bindings": {
                    (ss_id): wg_source_id
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let cm = Arc::new(ConfigManager::new(dir.path().into()).unwrap());
        let p1 = ports();
        cm.update_config(|c| {
            c.vpn = Some(VpnConfig {
                bind: "127.0.0.1".parse().unwrap(),
                ports: p1,
                ..Default::default()
            });
        })
        .await
        .unwrap();
        let mut state = AdminState::new(19113);
        state.config_manager = Some(cm.clone());
        state.policies = Arc::new(bifrost_policy::policy::Center::open(dir.path()));
        state.policies.reserve_private_network_namespace().unwrap();
        let state = Arc::new(state);

        let extra = ExtraListeners::bind_profile(dir.path(), None, &state)
            .await
            .unwrap()
            .unwrap();
        let slot = extra.managed.as_ref().unwrap().private_network.clone();
        assert!(slot.current().is_none());

        let server = ProxyServer::new(Default::default()).with_admin_state_shared(state.clone());
        let handle = tokio::spawn(async move { extra.serve(&server).await });

        // Enable non-WireGuard listeners first while WireGuard is still off.
        update_single(&state, "ss", Some(true), Some(p1.ss_port))
            .await
            .unwrap();
        update_single(&state, "trojan", Some(true), Some(p1.trojan_port))
            .await
            .unwrap();
        update_single(&state, "tuic", Some(true), Some(p1.tuic_port))
            .await
            .unwrap();
        assert!(slot.current().is_none());

        let ss_creds = Credentials::load(dir.path()).unwrap().ss_password;
        let ss_server_key = ss_creds.split_once(':').unwrap().0.to_string();
        let ss_client_password = format!("{ss_server_key}:{ss_user_secret}");

        let connect_ss_private = |port: u16, target_ip: &'static str, password: String| async move {
            let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let mut client = ss::client(
                stream,
                "2022-blake3-aes-256-gcm",
                &password,
                target_ip,
                7455,
            )
            .await
            .unwrap();
            client.write_all(b"hi").await.unwrap();
            client
        };

        // Enable WireGuard via update_single: shared slot updates immediately.
        update_single(&state, "wireguard", Some(true), Some(p1.wireguard_port))
            .await
            .unwrap();
        let net1 = slot
            .current()
            .expect("WireGuard enable must populate shared slot");

        let policy_rev = state.policies.private_network_policy().revision;
        state
            .policies
            .set_private_network_policy(
                policy_rev,
                PrivateNetworkPolicySpec {
                    enabled: true,
                    rules: vec![PrivateRule {
                        full: false,
                        from: wg_source_id.into(),
                        to: wg_target_id.into(),
                        tcp: vec![7455],
                        udp: vec![],
                    }],
                    groups: vec![],
                },
            )
            .unwrap();

        let online_target = || {
            let account = state
                .policies
                .devices
                .accounts("wireguard")
                .into_iter()
                .find(|a| a.id == wg_target_id)
                .unwrap();
            let presence = account.wireguard_session();
            presence.authenticated("127.0.0.1:41000".parse().unwrap());
            (account, presence)
        };
        let (wg_target_account, _presence1) = online_target();
        let ss_account = state
            .policies
            .devices
            .accounts("ss")
            .into_iter()
            .find(|a| a.id == ss_id)
            .expect("ss_id must be in attached ss accounts");
        assert!(
            crate::proxy::encrypted::tunnels::wireguard::bridge::BridgeContext::capture(
                slot.current().as_ref(),
                &state.policies,
                "ss",
                &ss_account,
            )
            .is_some(),
            "BridgeContext::capture must succeed for bound ss account"
        );
        let (reg1, mut rx1) = net1.register(&wg_target_account).unwrap();

        // Already-running managed SS listener dynamically reads net1 and delivers TCP SYN.
        let c1 = connect_ss_private(p1.ss_port, wg_target_ip, ss_client_password.clone()).await;
        let forwarded1 = tokio::time::timeout(Duration::from_secs(3), rx1.recv())
            .await
            .expect("managed SS listener must reach active WireGuard PrivateNetwork")
            .expect("target peer channel open");
        assert_eq!(forwarded1.bytes[9], 6);
        drop(c1);
        drop(reg1);
        drop(rx1);

        // Rebind WireGuard port via update_single: slot swaps to a fresh Network instance.
        let p2 = ports();
        update_single(&state, "wireguard", None, Some(p2.wireguard_port))
            .await
            .unwrap();
        let net2 = slot
            .current()
            .expect("WireGuard rebind must keep shared slot populated");
        assert!(!Arc::ptr_eq(&net1, &net2));
        let mut released = false;
        for _ in 0..40 {
            if Arc::strong_count(&net1) == 1 {
                released = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            released,
            "non-WireGuard listeners must not retain stale PrivateNetwork"
        );
        drop(net1);

        // The same managed SS listener now delivers into the rebound net2 instance.
        let (wg_target_account2, _presence2) = online_target();
        let (reg2, mut rx2) = net2.register(&wg_target_account2).unwrap();
        let c2 = connect_ss_private(p1.ss_port, wg_target_ip, ss_client_password.clone()).await;
        let forwarded2 = tokio::time::timeout(Duration::from_secs(3), rx2.recv())
            .await
            .expect("managed SS listener must follow WireGuard port rebind")
            .expect("target peer channel open");
        assert_eq!(forwarded2.bytes[9], 6);
        drop(c2);
        drop(reg2);
        drop(rx2);

        // Rebind via RebindAll (Managed::change) also updates the shared slot.
        let p3 = ports();
        let current_ports = cm.config().await.vpn.unwrap().ports;
        let next_ports = VpnPorts {
            wireguard_port: p3.wireguard_port,
            ..current_ports
        };
        change(&state, current_ports, next_ports).await.unwrap();
        let net3 = slot
            .current()
            .expect("RebindAll must keep shared slot populated");
        assert!(!Arc::ptr_eq(&net2, &net3));
        drop(net2);

        // Disable WireGuard: shared slot clears immediately and releases old Network.
        update_single(&state, "wireguard", Some(false), None)
            .await
            .unwrap();
        assert!(slot.current().is_none());
        let mut cleared = false;
        for _ in 0..40 {
            if Arc::strong_count(&net3) == 1 {
                cleared = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            cleared,
            "disabling WireGuard must release active PrivateNetwork"
        );
        drop(net3);

        // After WireGuard disable, managed SS listener rejects private bridge connections.
        let mut c3 = connect_ss_private(p1.ss_port, wg_target_ip, ss_client_password).await;
        let mut buf = [0u8; 16];
        let closed = tokio::time::timeout(Duration::from_secs(3), c3.read(&mut buf))
            .await
            .expect("rejected private bridge must close promptly");
        assert!(matches!(closed, Ok(0) | Err(_)));

        handle.abort();
        let _ = handle.await;
    }
}
