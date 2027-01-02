mod vpn;
use super::*;
use crate::proxy::encrypted::{
    ss, trojan,
    tunnels::{quic, wireguard, Routes},
};
use bifrost_tls::{
    ca::generate_named_root_ca, load_root_ca, save_root_ca, CertificateAuthority,
    DynamicCertGenerator,
};
use rustls::{
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
    ServerConfig,
};
use std::path::Path;
use tokio_rustls::TlsAcceptor;
pub use vpn::VpnProfile;

const ROTATE_AFTER: Duration = Duration::from_secs(24 * 3600);

#[derive(Debug)]
struct Identity {
    ca: Arc<CertificateAuthority>,
    name: String,
    current: std::sync::RwLock<Arc<CertifiedKey>>,
}

impl Identity {
    fn load(name: String, dir: &Path) -> Result<Arc<Self>> {
        let cert = dir.join("ca.crt");
        let key = dir.join("ca.key");
        let ca = if dir.try_exists()? {
            load_root_ca(&cert, &key)?
        } else {
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(dir)?;
            let ca = generate_named_root_ca(&format!("Bifrost TLS CA ({name})"))?;
            save_root_ca(&cert, &key, &ca)?;
            ca
        };
        let identity = Arc::new(Identity::new(name, Arc::new(ca))?);
        Ok(identity)
    }
    async fn renew(&self) {
        let mut delay = ROTATE_AFTER;
        loop {
            tokio::time::sleep(delay).await;
            delay = self.rotate_and_next_delay();
        }
    }

    fn new(name: String, ca: Arc<CertificateAuthority>) -> Result<Self> {
        let key = DynamicCertGenerator::issue_proxy_identity(ca.clone(), &name)?;
        Ok(Self {
            ca,
            name,
            current: std::sync::RwLock::new(Arc::new(key)),
        })
    }

    fn rotate_and_next_delay(&self) -> Duration {
        match self.rotate() {
            Ok(()) => ROTATE_AFTER,
            Err(err) => {
                error!("Proxy certificate rotation failed: {err}");
                Duration::from_secs(300)
            }
        }
    }

    fn rotate(&self) -> Result<()> {
        let next = DynamicCertGenerator::issue_proxy_identity(self.ca.clone(), &self.name)?;
        *self.current.write().expect("proxy identity lock") = Arc::new(next);
        Ok(())
    }
}

impl ResolvesServerCert for Identity {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.current.read().expect("proxy identity lock").clone())
    }
}

/// TLS listener with a private CA and an automatically renewed server identity.
pub struct HttpsListener {
    listener: TcpListener,
    identity: Arc<Identity>,
    acceptor: TlsAcceptor,
}

impl HttpsListener {
    pub async fn bind(addr: SocketAddr, name: String, dir: &Path) -> Result<Self> {
        crate::ensure_crypto_provider();
        let listener = TcpListener::bind(addr).await?;
        let identity = Identity::load(name, dir)?;
        let mut config = ServerConfig::builder_with_provider(bifrost_tls::crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 supported")
            .with_no_client_auth()
            .with_cert_resolver(identity.clone());
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.send_tls13_tickets = 0;
        Ok(Self {
            listener,
            identity,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        })
    }

    pub async fn serve(self, server: &ProxyServer) -> Result<()> {
        self.run(|listener, acceptor| server.serve_transport(listener, Some(acceptor)))
            .await
    }

    async fn run<F: std::future::Future<Output = Result<()>>>(
        self,
        serve: impl FnOnce(TcpListener, TlsAcceptor) -> F,
    ) -> Result<()> {
        let Self {
            listener,
            identity,
            acceptor,
        } = self;
        tokio::select! {
            result = serve(listener, acceptor) => result,
            _ = identity.renew() => unreachable!(),
        }
    }
}

// Deserialize map entries directly. A JSON object parsed into a HashMap would
// silently replace an earlier password if a user name appeared twice.
fn parse_users(key: &str, raw: Option<String>) -> Result<Vec<(String, String)>> {
    use serde::de::{Deserializer, MapAccess, Visitor};
    use std::collections::HashSet;

    struct Users;
    impl<'de> Visitor<'de> for Users {
        type Value = Vec<(String, String)>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a map of names to credentials")
        }

        fn visit_map<M: MapAccess<'de>>(
            self,
            mut map: M,
        ) -> std::result::Result<Self::Value, M::Error> {
            let mut users = Vec::new();
            while let Some(entry) = map.next_entry::<String, String>()? {
                users.push(entry);
            }
            Ok(users)
        }
    }

    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    // Deserializer errors may contain credentials. Only report the setting name.
    let invalid = || {
        BifrostError::Config(format!(
        "Invalid {key}. Expected a nonempty JSON object with unique names and unique credentials"
    ))
    };
    let mut json = serde_json::Deserializer::from_str(&raw);
    let users = json.deserialize_map(Users).map_err(|_| invalid())?;
    json.end().map_err(|_| invalid())?;
    let mut names = HashSet::new();
    let mut secrets = HashSet::new();
    if users.is_empty()
        || users.iter().any(|(name, secret)| {
            name.trim().is_empty()
                || name.trim() != name
                || secret.trim().is_empty()
                || !names.insert(name)
                || !secrets.insert(secret)
        })
    {
        return Err(invalid());
    }
    Ok(users)
}

struct QuicListener {
    endpoint: quinn::Endpoint,
    config: quinn::ServerConfig,
    initial_tuning: bifrost_storage::QuicTuning,
    auth: quic::Auth,
    site: Option<Arc<quic::Site>>,
    probe_user: Option<String>,
    identity: Arc<Identity>,
}
impl QuicListener {
    fn bind(
        dir: &Path,
        addr: SocketAddr,
        name: String,
        auth: quic::Auth,
        tuning: bifrost_storage::QuicTuning,
    ) -> Result<Self> {
        crate::ensure_crypto_provider();
        let identity = Identity::load(name, &dir.join(auth.protocol()))?;
        let mut tls = ServerConfig::builder_with_provider(bifrost_tls::crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 supported")
            .with_no_client_auth()
            .with_cert_resolver(identity.clone());
        tls.alpn_protocols = vec![b"h3".to_vec()];
        if tuning.zero_rtt_handshake {
            tls.send_tls13_tickets = 2;
            tls.max_early_data_size = u32::MAX;
        } else {
            tls.send_tls13_tickets = 0;
        }
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)
            .map_err(|e| BifrostError::Config(e.to_string()))?;
        let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        cfg.transport_config(auth.transport(&tuning));
        let endpoint = quic::socket::bind_server_endpoint(cfg.clone(), addr, &tuning)?;
        Ok(Self {
            identity,
            endpoint,
            config: cfg,
            initial_tuning: tuning,
            auth,
            site: None,
            probe_user: None,
        })
    }
    async fn serve(self, routes: Routes) -> Result<()> {
        let users = match &self.auth {
            quic::Auth::Tuic(users) => users
                .iter()
                .map(|(id, p)| (id.to_string(), p.clone()))
                .collect(),
            quic::Auth::Hysteria(users) => users.clone(),
        };
        routes.policies.devices.attach(
            self.auth.protocol(),
            self.endpoint.local_addr()?.port(),
            bifrost_policy::policy::devices::Endpoint::Tls {
                name: self.identity.name.clone(),
                ca: self.identity.ca.certificate_pem().into(),
            },
            users,
        );
        let addr = self.endpoint.local_addr()?;
        let protocol = self.auth.protocol();
        let probe = Arc::new(quic::Loopback::new(
            protocol,
            addr,
            self.identity.name.clone(),
            self.identity.ca.certificate_der()?,
            self.probe_user,
            routes.policies.clone(),
        ));
        let inspector = routes.inspection.clone();
        let _live = inspector.as_ref().map(|i| {
            i.state
                .vpn_listeners
                .register_with_probe(protocol, addr, Some(probe.clone()))
        });
        tokio::select! {
            result=quic::serve(self.endpoint,self.auth,routes,self.config,self.initial_tuning,self.site,probe)=>Ok(result?),
            _=self.identity.renew()=>unreachable!(),
        }
    }
}

/// Bind all opt-in sockets before the main listener reports readiness.
#[derive(Default)]
pub struct ExtraListeners {
    managed: Option<Box<vpn::Managed>>,
    admin: Option<admin_https::AdminHttps>,
    feed: Option<(tokio::net::TcpListener, std::path::PathBuf)>,
    https: Option<HttpsListener>,
    quic: Vec<QuicListener>,
    wireguard: Option<wireguard::Listener>,
    shadowsocks: Option<ss::Listener>,
    trojan: Option<(HttpsListener, Vec<(String, String)>)>,
}

impl ExtraListeners {
    pub fn configured() -> bool {
        [
            "BIFROST_POLICY_LISTEN",
            "BIFROST_POLICY_FEEDS",
            "BIFROST_HTTPS_LISTEN",
            "BIFROST_SS_LISTEN",
            "BIFROST_TROJAN_LISTEN",
            "BIFROST_HYSTERIA2_LISTEN",
            "BIFROST_TUIC_LISTEN",
            "BIFROST_WIREGUARD_LISTEN",
            "BIFROST_PRIVATE_NETWORK_HA_CONFIG",
            "BIFROST_PRIVATE_NETWORK_HA_SNAPSHOT_EXPORT",
            "BIFROST_PRIVATE_NETWORK_HA_READY_LISTEN",
        ]
        .iter()
        .chain(admin_https::SETTINGS.iter())
        .any(|key| std::env::var_os(key).is_some())
    }

    pub async fn bind(dir: &Path) -> Result<Option<Self>> {
        if !Self::configured() {
            return Ok(None);
        }
        Self::load(dir, |name| {
            std::env::var_os(name).map(|s| s.into_string().unwrap_or_default())
        })
        .await
        .map(Some)
    }

    async fn load(dir: &Path, read: impl Fn(&str) -> Option<String>) -> Result<Self> {
        Self::load_with_quic(dir, bifrost_storage::VpnQuic::default(), read).await
    }

    async fn load_with_quic(
        dir: &Path,
        quic_tuning: bifrost_storage::VpnQuic,
        read: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let ha = read("BIFROST_PRIVATE_NETWORK_HA_CONFIG").is_some();
        let auxiliary = read("BIFROST_PRIVATE_NETWORK_HA_SNAPSHOT_EXPORT").is_some()
            || read("BIFROST_PRIVATE_NETWORK_HA_READY_LISTEN").is_some();
        if (ha
            && (read("BIFROST_WIREGUARD_LISTEN").is_none()
                || read("BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL").is_none()))
            || (auxiliary && !ha)
        {
            return Err(BifrostError::Config("Private network HA requires an explicit WireGuard listener, private ACL and HA config".into()));
        }
        let address = |key: &str| -> Result<Option<SocketAddr>> {
            read(key)
                .map(|value| {
                    value
                        .parse()
                        .map_err(|_| BifrostError::Config(format!("Invalid {key}")))
                })
                .transpose()
        };
        let required = |key: &str| {
            read(key)
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| BifrostError::Config(format!("Missing {key}")))
        };
        let users = |key: &str| parse_users(key, read(key));
        let mut listeners = Self {
            admin: admin_https::AdminHttps::bind(&read).await?,
            ..Self::default()
        };
        if let Some(addr) = address("BIFROST_POLICY_LISTEN")? {
            let path = std::path::PathBuf::from(required("BIFROST_POLICY_FEEDS")?);
            if !addr.ip().is_loopback() || !path.is_file() {
                return Err(BifrostError::Config(
                    "Policy feeds require a loopback address and private template file".into(),
                ));
            }
            listeners.feed = Some((tokio::net::TcpListener::bind(addr).await?, path));
        } else if read("BIFROST_POLICY_FEEDS").is_some() {
            return Err(BifrostError::Config("Missing BIFROST_POLICY_LISTEN".into()));
        }
        if let Some(addr) = address("BIFROST_HTTPS_LISTEN")? {
            let name = required("BIFROST_HTTPS_NAME")?;
            listeners.https =
                Some(HttpsListener::bind(addr, name, &dir.join("https-proxy")).await?);
        }
        if let Some(addr) = address("BIFROST_SS_LISTEN")? {
            let method = required("BIFROST_SS_METHOD")?;
            let password = required("BIFROST_SS_PASSWORD")?;
            let users = users("BIFROST_SS_USERS")?;
            listeners.shadowsocks = Some(ss::bind(addr, &method, &password, &users).await?);
        }
        if let Some(addr) = address("BIFROST_TROJAN_LISTEN")? {
            let name = required("BIFROST_TROJAN_NAME")?;
            let users = users("BIFROST_TROJAN_USERS")?;
            let passwords = if users.is_empty() {
                vec![(String::new(), required("BIFROST_TROJAN_PASSWORD")?)]
            } else {
                if read("BIFROST_TROJAN_PASSWORD").is_some() {
                    return Err(BifrostError::Config(
                        "Set only one of BIFROST_TROJAN_PASSWORD and BIFROST_TROJAN_USERS".into(),
                    ));
                }
                users
            };
            let tls = HttpsListener::bind(addr, name, &dir.join("trojan")).await?;
            listeners.trojan = Some((tls, passwords));
        }
        if let Some(addr) = address("BIFROST_HYSTERIA2_LISTEN")? {
            let name = required("BIFROST_HYSTERIA2_NAME")?;
            let mut accounts = users("BIFROST_HYSTERIA2_USERS")?;
            if accounts.is_empty() {
                accounts.push((String::new(), required("BIFROST_HYSTERIA2_PASSWORD")?));
            } else if read("BIFROST_HYSTERIA2_PASSWORD").is_some() {
                return Err(BifrostError::Config(
                    "Set only one of BIFROST_HYSTERIA2_PASSWORD and BIFROST_HYSTERIA2_USERS".into(),
                ));
            }
            let mut listener = QuicListener::bind(
                dir,
                addr,
                name,
                quic::Auth::Hysteria(accounts),
                quic_tuning.hysteria2,
            )?;
            if let Some(html) = read("BIFROST_HYSTERIA2_WEB_HTML") {
                listener.site = Some(Arc::new(
                    quic::Site::new(
                        &listener.identity.name,
                        listener.endpoint.local_addr()?.port(),
                        html,
                    )
                    .map_err(|_| {
                        BifrostError::Config(
                            "BIFROST_HYSTERIA2_WEB_HTML must be nonempty and at most 64 KiB".into(),
                        )
                    })?,
                ));
            }
            listeners.quic.push(listener);
        }
        if let Some(addr) = address("BIFROST_TUIC_LISTEN")? {
            let name = required("BIFROST_TUIC_NAME")?;
            let auth = quic::Auth::tuic(users("BIFROST_TUIC_USERS")?).map_err(|_| {
                BifrostError::Config(
                    "BIFROST_TUIC_USERS requires unique UUID keys and passwords".into(),
                )
            })?;
            listeners
                .quic
                .push(QuicListener::bind(dir, addr, name, auth, quic_tuning.tuic)?);
        }
        for q in &mut listeners.quic {
            let protocol = q.auth.protocol().to_ascii_uppercase();
            q.probe_user =
                read(&format!("BIFROST_{protocol}_PROBE_USER")).filter(|id| !id.trim().is_empty());
        }
        if let Some(addr) = address("BIFROST_WIREGUARD_LISTEN")? {
            listeners.wireguard=Some(wireguard::Listener::bind(addr,&read).await.map_err(|e|{
                if e.kind()==std::io::ErrorKind::InvalidData{
                    BifrostError::Config("Invalid WireGuard key or peer. Check BIFROST_WIREGUARD_PRIVATE_KEY, PEER_PUBLIC_KEY and PEER_IPS".into())
                }else{e.into()}
            })?);
        }
        Ok(listeners)
    }

    fn certificates(&self) -> Result<Vec<bifrost_core::ProxyCertificate>> {
        let mut certificates = Vec::new();
        for (protocol, listener) in [
            ("https", self.https.as_ref()),
            ("trojan", self.trojan.as_ref().map(|(tls, _)| tls)),
        ] {
            if let Some(listener) = listener {
                certificates.push(bifrost_core::ProxyCertificate::new(
                    protocol,
                    listener.listener.local_addr()?,
                    &listener.identity.name,
                    listener.identity.ca.certificate_der()?.as_ref(),
                ));
            }
        }
        for q in &self.quic {
            certificates.push(bifrost_core::ProxyCertificate::new(
                q.auth.protocol(),
                q.endpoint.local_addr()?,
                &q.identity.name,
                q.identity.ca.certificate_der()?.as_ref(),
            ));
        }
        Ok(certificates)
    }
    pub async fn serve(mut self, server: &ProxyServer) -> Result<()> {
        if let Some(managed) = self.managed.take() {
            return managed.serve(self, server).await;
        }
        if let Some(state) = server.admin_state() {
            *state.proxy_certificates.write() = self.certificates()?;
        }
        self.serve_bound(server, wireguard::private_network::NetworkSlot::default())
            .await
    }
    async fn serve_bound(
        self,
        server: &ProxyServer,
        private_network: wireguard::private_network::NetworkSlot,
    ) -> Result<()> {
        let policies = server
            .admin_state()
            .map(|s| s.policies.clone())
            .unwrap_or_default();
        let mut tasks = futures_util::stream::FuturesUnordered::new();
        use futures_util::{FutureExt, StreamExt};
        // Keep registrations alive exactly as long as this group of listeners.
        let mut live = Vec::new();
        let mut register = |protocol, addr| {
            if let Some(state) = server.admin_state() {
                live.push(state.vpn_listeners.register(protocol, addr));
            }
        };
        if let Some(admin) = self.admin {
            tasks.push(admin.serve(server).boxed());
        }
        if let Some(https) = self.https {
            register("https", https.listener.local_addr()?);
            tasks.push(https.serve(server).boxed());
        }
        if let Some((listener, path)) = self.feed {
            let registry = policies.clone();
            tasks.push(
                async move { Ok(bifrost_policy::policy::serve(registry, listener, path).await?) }
                    .boxed(),
            );
        }
        let inspector = |port| {
            server.admin_state().map(|state| {
                Arc::new(crate::proxy::encrypted::inspect::Inspector {
                    dns: server.dns_resolver.clone(),
                    port,
                    state: state.clone(),
                    tls: server.tls_config.clone(),
                    push: server.push_manager.clone(),
                    verbose: server.config.verbose_logging,
                })
            })
        };
        let mut _private_network_guard = None;
        if let Some(wg) = &self.wireguard {
            let wg_private = wg.private_network();
            if let Some(network) = &wg_private {
                // Seeds only if absent. Disabled never-enabled listener remains
                // ordinary; once enabled/bound, namespace reservation is sticky.
                network.initialize(&policies)?;
            }
            _private_network_guard = private_network.publish(wg_private);
        }
        let routes = |port| Routes {
            inspection: inspector(port),
            rules: server.rules.clone(),
            dns: server.dns_resolver.clone(),
            policies: policies.clone(),
            private_network: private_network.clone(),
        };
        for q in self.quic {
            let context = routes(q.endpoint.local_addr()?.port());
            tasks.push(q.serve(context).boxed());
        }
        if let Some(wg) = self.wireguard {
            register("wireguard", wg.local_addr()?);
            let context = routes(wg.port()?);
            tasks.push(async move { Ok(wg.serve(context).await?) }.boxed());
        }
        if let Some(ss) = self.shadowsocks {
            let policies = policies.clone();
            let private_network = private_network.clone();
            register("ss", ss.local_addr()?);
            let inspect = inspector(ss.port()?);
            tasks.push(
                async move {
                    Ok(ss
                        .with_rules(
                            server.rules.clone(),
                            server.dns_resolver.clone(),
                            policies,
                            inspect,
                            private_network,
                        )
                        .serve()
                        .await?)
                }
                .boxed(),
            );
        }
        if let Some((tls, passwords)) = self.trojan {
            register("trojan", tls.listener.local_addr()?);
            let inspection = inspector(tls.listener.local_addr()?.port());
            let endpoint = bifrost_policy::policy::devices::Endpoint::Tls {
                name: tls.identity.name.clone(),
                ca: tls.identity.ca.certificate_pem().into(),
            };
            tasks.push(
                tls.run(|listener, acceptor| async move {
                    Ok(trojan::serve(
                        listener,
                        acceptor,
                        (passwords, endpoint),
                        inspection,
                        policies,
                        server.rules.clone(),
                        server.dns_resolver.clone(),
                        private_network,
                    )
                    .await?)
                })
                .boxed(),
            );
        }
        match tasks.next().await {
            Some(result) => result,
            None => std::future::pending().await,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SecureProxy;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::http::connect_via_upstream_http_proxy_tunnel as tunnel;
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn user_lists_reject_ambiguous_or_empty_credentials_without_disclosing_them() {
        let key = "BIFROST_TROJAN_USERS";
        assert!(parse_users(key, None).unwrap().is_empty());
        for raw in [
            "",
            "{}",
            "[]",
            "null",
            r#"{"alice":"sensitive"} trailing"#,
            r#"{"alice":"sensitive","alice":"different"}"#,
            r#"{"alice":"sensitive","bob":"sensitive"}"#,
            r#"{"alice":""}"#,
            r#"{"alice":"  "}"#,
            r#"{"":"sensitive"}"#,
            r#"{" alice":"sensitive"}"#,
            r#"{"alice":{"password":"sensitive"}}"#,
        ] {
            let error = parse_users(key, Some(raw.into())).unwrap_err().to_string();
            assert!(error.contains(key));
            assert!(!error.contains("sensitive"));
        }
        let users = parse_users(key, Some(r#"{"alice":"a:1","bob":"b/2"}"#.into())).unwrap();
        assert_eq!(
            users,
            [("alice".into(), "a:1".into()), ("bob".into(), "b/2".into())]
        );
    }

    #[tokio::test]
    async fn multi_user_listeners_never_fall_back_to_a_shared_password() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let settings = |name: &str| {
            Some(
                match name {
                    "BIFROST_TROJAN_LISTEN" | "BIFROST_SS_LISTEN" => "127.0.0.1:0",
                    "BIFROST_TROJAN_NAME" => "localhost",
                    "BIFROST_TROJAN_USERS" => r#"{"one":"first","two":"second"}"#,
                    "BIFROST_SS_METHOD" => "2022-blake3-aes-128-gcm",
                    "BIFROST_SS_PASSWORD" => "AAECAwQFBgcICQoLDA0ODw==",
                    "BIFROST_SS_USERS" => {
                        r#"{"one":"AQEBAQEBAQEBAQEBAQEBAQ==","two":"AgICAgICAgICAgICAgICAg=="}"#
                    }
                    _ => return None,
                }
                .to_owned(),
            )
        };
        std::fs::create_dir(&dir).unwrap();
        let invalid = ExtraListeners::load(&dir, |name| {
            if name == "BIFROST_TROJAN_PASSWORD" {
                Some("do-not-display".into())
            } else {
                settings(name)
            }
        })
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(invalid.contains("BIFROST_TROJAN_USERS"));
        assert!(!invalid.contains("do-not-display"));
        let active = ExtraListeners::load(&dir, settings).await.unwrap();
        assert_eq!(active.trojan.unwrap().1.len(), 2);
        assert!(active.shadowsocks.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn extra_listeners_validate_each_config_before_serving() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let values = [
            ("BIFROST_HTTPS_LISTEN", "127.0.0.1:0"),
            ("BIFROST_HTTPS_NAME", "localhost"),
            ("BIFROST_SS_LISTEN", "127.0.0.1:0"),
            ("BIFROST_SS_METHOD", "aes-256-gcm"),
            ("BIFROST_SS_PASSWORD", "ss-test"),
            ("BIFROST_TROJAN_LISTEN", "127.0.0.1:0"),
            ("BIFROST_TROJAN_NAME", "localhost"),
            ("BIFROST_TROJAN_PASSWORD", "trojan-test"),
        ];
        std::fs::create_dir(&dir).unwrap();
        for (bad_key, _) in values {
            let result = ExtraListeners::load(&dir, |name| {
                values
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| if name == bad_key { " " } else { v }.to_string())
            })
            .await;
            let error = result.err().expect("invalid listener configuration");
            assert!(error.to_string().contains(bad_key));
        }
        let listeners = ExtraListeners::load(&dir, |name| {
            values
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        })
        .await
        .unwrap();
        assert!(listeners.shadowsocks.is_some());
        assert!(listeners.https.is_some());
        assert!(listeners.trojan.is_some());
        assert_ne!(
            std::fs::read(dir.join("https-proxy/ca.crt")).unwrap(),
            std::fs::read(dir.join("trojan/ca.crt")).unwrap()
        );
        // Exercise the same listener fan-out used by the CLI, including both
        // encrypted tasks, and verify a real client can relay through it.
        let tls = &listeners.trojan.as_ref().unwrap().0;
        let addr = tls.listener.local_addr().unwrap();
        let connector = tokio_rustls::TlsConnector::from(
            bifrost_tls::TlsConfig::build_client_config_with_custom_ca(vec![tls
                .identity
                .ca
                .certificate_der()
                .unwrap()])
            .unwrap(),
        );
        let server = ProxyServer::new(ProxyConfig::default());
        let task = tokio::spawn(async move { listeners.serve(&server).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let tcp = TcpStream::connect(addr).await.unwrap();
            let mut client = connector
                .connect("localhost".try_into().unwrap(), tcp)
                .await
                .unwrap();
            trojan::handshake(
                &mut client,
                "trojan-test",
                "127.0.0.1",
                origin.local_addr().unwrap().port(),
                false,
            )
            .await
            .unwrap();
            let mut peer = origin.accept().await.unwrap().0;
            peer.write_all(b"ok").await.unwrap();
            let mut data = [0; 2];
            client.read_exact(&mut data).await.unwrap();
            assert_eq!(&data, b"ok");
        })
        .await
        .unwrap();
        task.abort();
        let _ = task.await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_rotation_keeps_identity_and_retries_in_five_minutes() {
        crate::ensure_crypto_provider();
        let mut identity = Identity::new(
            "localhost".into(),
            Arc::new(bifrost_tls::generate_root_ca().unwrap()),
        )
        .unwrap();
        let old = identity.current.read().unwrap().clone();
        identity.name = "非ASCII".into();
        assert_eq!(identity.rotate_and_next_delay(), Duration::from_secs(300));
        assert!(Arc::ptr_eq(&old, &identity.current.read().unwrap()));
        identity.name = "localhost".into();
        assert_eq!(identity.rotate_and_next_delay(), ROTATE_AFTER);
        assert!(!Arc::ptr_eq(&old, &identity.current.read().unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn listener_rotates_every_24_hours() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let https = HttpsListener::bind("127.0.0.1:0".parse().unwrap(), "localhost".into(), &dir)
            .await
            .unwrap();
        let identity = https.identity.clone();
        let leaf = || identity.current.read().unwrap().cert[0].clone();
        let server =
            tokio::spawn(
                async move { https.serve(&ProxyServer::new(ProxyConfig::default())).await },
            );
        tokio::task::yield_now().await;
        for _ in 0..2 {
            let before = leaf();
            tokio::time::advance(Duration::from_secs(86400 - 1)).await;
            tokio::task::yield_now().await;
            assert_eq!(before, leaf());
            tokio::time::advance(Duration::from_secs(1)).await;
            tokio::task::yield_now().await;
            assert_ne!(before, leaf());
        }
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn native_https_chain_authenticates_and_rotates_without_closing_tunnels() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let addr = "127.0.0.1:0".parse().unwrap();
        let bind = || HttpsListener::bind(addr, "127.0.0.1".into(), &dir);
        let initial = bind().await.unwrap();
        let hash = hex::encode(Sha256::digest(
            initial.identity.ca.certificate_der().unwrap().as_ref(),
        ));
        let first_port = initial.listener.local_addr().unwrap().port();
        struct ProxyCertAdminStub;
        #[async_trait::async_trait]
        impl bifrost_traffic::AdminRequestHandler for ProxyCertAdminStub {
            async fn handle_http(
                &self,
                req: hyper::Request<hyper::body::Incoming>,
                _push: Option<bifrost_traffic::SharedPushManager>,
                _peer: Option<SocketAddr>,
            ) -> hyper::Response<bifrost_traffic::AdminBoxBody> {
                let status = if req.uri().path() == "/_bifrost/api/cert/proxy" {
                    hyper::StatusCode::OK
                } else {
                    hyper::StatusCode::NOT_FOUND
                };
                hyper::Response::builder()
                    .status(status)
                    .body(
                        http_body_util::Full::new(bytes::Bytes::from_static(b"[]"))
                            .map_err(|never| match never {})
                            .boxed(),
                    )
                    .unwrap()
            }
            async fn handle_https(
                &self,
                _req: hyper::Request<hyper::body::Incoming>,
                _push: Option<bifrost_traffic::SharedPushManager>,
                _peer: SocketAddr,
            ) -> hyper::Response<bifrost_traffic::AdminBoxBody> {
                unreachable!()
            }
            async fn handle_sync_login_callback(
                &self,
                _req: hyper::Request<hyper::body::Incoming>,
            ) -> hyper::Response<bifrost_traffic::AdminBoxBody> {
                unreachable!()
            }
            async fn handle_trust_probe_proxy_configured(
                &self,
                _req: hyper::Request<hyper::body::Incoming>,
                _peer: SocketAddr,
                _push: Option<&bifrost_traffic::SharedPushManager>,
            ) -> hyper::Response<bifrost_traffic::AdminBoxBody> {
                unreachable!()
            }
            fn is_active_trust_probe_target(&self, _host: &str, _port: u16) -> bool {
                false
            }
            fn remote_http_admin_enabled(&self) -> bool {
                false
            }
            fn badge_rules_json(&self) -> String {
                "{}".to_string()
            }
        }
        let state = Arc::new(
            crate::runtime::ProxyRuntime::new(first_port)
                .with_admin_handler(Arc::new(ProxyCertAdminStub)),
        );
        let unconfigured_proxy =
            ProxyServer::new(ProxyConfig::default()).with_admin_state_shared(state.clone());
        let listeners = ExtraListeners {
            https: Some(initial),
            ..Default::default()
        };
        let unconfigured = tokio::spawn(async move { listeners.serve(&unconfigured_proxy).await });
        let endpoint = format!("https://127.0.0.1:{first_port}?ca-sha256={hash}");
        let denied = tunnel(&endpoint, "localhost", 443, None).await.unwrap_err();
        assert!(denied.to_string().contains("407"), "{denied}");
        // Verify the actual WebUI listener with just the public CA exported by the API.
        let public = state.proxy_certificates.read()[0].clone();
        assert_eq!(public.ca_pin, format!("ca-sha256={hash}"));
        use rustls::pki_types::{pem::PemObject, CertificateDer};
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_slice(public.ca_pem.as_bytes()).unwrap())
            .unwrap();
        let client = bifrost_tls::client_config_builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
        let tcp = TcpStream::connect(("127.0.0.1", first_port)).await.unwrap();
        let mut tls = connector
            .connect("127.0.0.1".try_into().unwrap(), tcp)
            .await
            .unwrap();
        tls.write_all(format!("GET /_bifrost/api/cert/proxy HTTP/1.1\r\nHost: 127.0.0.1:{first_port}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut status = [0; 12];
        tls.read_exact(&mut status).await.unwrap();
        assert_eq!(&status, b"HTTP/1.1 200");
        unconfigured.abort();
        let _ = unconfigured.await;
        let https = bind().await.unwrap();
        let identity = https.identity.clone();
        let port = https.listener.local_addr().unwrap().port();
        let endpoint = format!("127.0.0.1:{port}?ca-sha256={hash}");
        let rule = format!("https://user:pass@{endpoint}");
        let proxy = ProxyServer::new(ProxyConfig {
            userpass_auth: Some(UserPassAuthConfig {
                enabled: true,
                accounts: vec![bifrost_core::UserPassAccountConfig {
                    username: "user".into(),
                    password: Some("pass".into()),
                    enabled: true,
                }],
                loopback_requires_auth: false,
            }),
            ..ProxyConfig::default()
        });
        let server = tokio::spawn(async move { https.serve(&proxy).await });
        let origin = TcpListener::bind(addr).await.unwrap();
        let target = origin.local_addr().unwrap().port();
        let err = tunnel(&format!("https://{endpoint}"), "127.0.0.1", target, None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("407"), "{err}");
        let bad_pin = rule.replace(&hash, &"0".repeat(64));
        assert!(tunnel(&bad_pin, "127.0.0.1", target, None).await.is_err());
        let mut first = tunnel(&rule, "127.0.0.1", target, None).await.unwrap();
        let (mut peer, _) = origin.accept().await.unwrap();
        let previous = identity
            .current
            .read()
            .expect("proxy identity lock")
            .clone();
        identity.rotate().unwrap();
        let current = identity
            .current
            .read()
            .expect("proxy identity lock")
            .clone();
        assert_ne!(previous.cert[0], current.cert[0]);
        assert_ne!(previous.key.public_key(), current.key.public_key());
        assert_eq!(previous.cert[1], current.cert[1]);
        let _next = tunnel(&rule, "127.0.0.1", target, None).await.unwrap();
        first.write_u8(42).await.unwrap();
        first.flush().await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 42);
        drop(origin);
        assert!(tunnel(&rule, "127.0.0.1", target, None).await.is_err());
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod udp_tunnel_tests;
