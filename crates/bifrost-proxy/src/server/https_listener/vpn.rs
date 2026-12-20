use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_admin::vpn::{Control, Rebind};
use bifrost_core::{UserPassAccountConfig, UserPassAuthConfig};
use bifrost_storage::{ListenerMode, SharedConfigManager, VpnConfig, VpnPorts};
use boringtun::x25519::{PublicKey, StaticSecret};
use futures_util::{future::BoxFuture, FutureExt};
use rand::{rngs::OsRng, RngCore};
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
fn random() -> [u8; 32] {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes
}
fn pair() -> (String, String) {
    let key = StaticSecret::from(random());
    (
        STANDARD.encode(key.to_bytes()),
        STANDARD.encode(PublicKey::from(&key).as_bytes()),
    )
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
            let password = || base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random());
            let (wireguard_private_key, wireguard_public_key) = pair();
            let (private, client_public_key) = pair();
            let creds = Self {
                https_password: password(),
                ss_password: format!(
                    "{}:{}",
                    STANDARD.encode(random()),
                    STANDARD.encode(random())
                ),
                trojan_password: password(),
                hysteria2_password: password(),
                tuic_users: BTreeMap::from([(uuid::Uuid::new_v4().to_string(), password())]),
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
    creds: Credentials,
}

fn env(key: &str) -> Option<String> {
    std::env::var_os(key).map(|s| s.into_string().unwrap_or_default())
}

impl VpnProfile {
    pub fn new(dir: &Path, mode: ListenerMode, config: VpnConfig) -> Result<Self> {
        Self::validate(mode, config.ports)?;
        let creds = Credentials::load(dir)?;
        Ok(Self {
            dir: dir.into(),
            mode,
            config,
            creds,
        })
    }

    pub fn proxy_auth(&self) -> UserPassAuthConfig {
        UserPassAuthConfig {
            enabled: true,
            loopback_requires_auth: false,
            accounts: vec![UserPassAccountConfig {
                username: "vpn".into(),
                password: Some(self.creds.https_password.clone()),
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
        self.mode == ListenerMode::Vpn || name == "HTTPS"
    }

    fn setting(&self, key: &str) -> Option<String> {
        let c = &self.creds;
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

    async fn bind(&self, name: &str, port: u16) -> Result<ExtraListeners> {
        let prefix = format!("BIFROST_{name}_");
        let listen = format!("{prefix}LISTEN");
        if env(&listen).is_some() {
            return Err(BifrostError::Config(format!(
                "Remove {listen} before using managed listeners"
            )));
        }
        ExtraListeners::load(&self.dir, |key| {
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
    cm: SharedConfigManager,
    rx: mpsc::Receiver<Rebind>,
}

impl ExtraListeners {
    pub async fn bind_profile(
        dir: &Path,
        profile: Option<VpnProfile>,
        state: &AdminState,
    ) -> Result<Option<Self>> {
        if let Some(cm) = &state.config_manager {
            cm.vpn_quic()
                .await
                .validate()
                .map_err(|e| BifrostError::Config(e.into()))?;
        }
        let Some(profile) = profile else {
            return Self::bind(dir).await;
        };
        let mut extra = Self::load(dir, |key| {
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
                bound.insert(name, profile.bind(name, port).await?);
            }
        }
        let cm = state
            .config_manager
            .clone()
            .ok_or_else(|| BifrostError::Config("Missing ConfigManager".into()))?;
        let (tx, rx) = mpsc::channel(4);
        state
            .vpn
            .set(Control {
                mode: profile.mode,
                tx,
            })
            .map_err(|_| BifrostError::Config("Duplicate VPN controller".into()))?;
        extra.managed = Some(Box::new(Managed {
            profile,
            bound,
            cm,
            rx,
        }));
        Ok(Some(extra))
    }

    pub async fn persist_profile(&self) -> Result<()> {
        if let Some(m) = &self.managed {
            m.cm.update_config(|c| c.vpn = Some(m.profile.config.clone()))
                .await?;
        }
        Ok(())
    }
}

impl Managed {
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
        VpnProfile::validate(p.mode, ports)?;
        let state = server
            .admin_state()
            .expect("managed server has admin state");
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
                .bind(name, port)
                .await
                .map_err(|_| BifrostError::Config(format!("Cannot bind {name} port {port}")))?;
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
            tasks.insert(name, listener.serve_bound(server).boxed());
        }
        *state.proxy_certificates.write() = certs;
        Ok(())
    }
    pub(super) async fn serve(mut self, extra: ExtraListeners, server: &ProxyServer) -> Result<()> {
        let mut tasks = Tasks::new();
        let mut certs = extra.certificates()?;
        for (name, listener) in std::mem::take(&mut self.bound) {
            certs.extend(listener.certificates()?);
            tasks.insert(name, listener.serve_bound(server).boxed());
        }
        *server
            .admin_state()
            .expect("managed server has admin state")
            .proxy_certificates
            .write() = certs;
        tasks.insert("static", extra.serve_bound(server).boxed());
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
                    let result = self.change(server, &mut tasks, req.expected, req.ports)
                        .await.map_err(|e| e.to_string());
                    let _ = req.reply.send(result);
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
            .send(Rebind {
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
}
