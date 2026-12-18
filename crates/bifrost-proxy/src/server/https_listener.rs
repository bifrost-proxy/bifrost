use super::*;
use bifrost_tls::{
    generate_root_ca, load_root_ca, save_root_ca, CertificateAuthority, DynamicCertGenerator,
};
use rustls::{
    server::{ClientHello, ResolvesServerCert},
    sign::CertifiedKey,
    ServerConfig,
};
use std::path::Path;
use tokio_rustls::TlsAcceptor;

const ROTATE_AFTER: Duration = Duration::from_secs(24 * 3600);

#[derive(Debug)]
struct Identity {
    ca: Arc<CertificateAuthority>,
    name: String,
    current: std::sync::RwLock<Arc<CertifiedKey>>,
}

impl Identity {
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
                error!("HTTPS proxy certificate rotation failed: {err}");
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

/// A dedicated HTTPS socket shares the main proxy's rules and authentication.
pub struct HttpsListener {
    listener: TcpListener,
    identity: Arc<Identity>,
    acceptor: TlsAcceptor,
}

impl HttpsListener {
    pub async fn bind(addr: SocketAddr, name: String, dir: &Path) -> Result<Self> {
        crate::ensure_crypto_provider();
        let listener = TcpListener::bind(addr).await?;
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
            let ca = generate_root_ca()?;
            save_root_ca(&cert, &key, &ca)?;
            ca
        };
        let identity = Arc::new(Identity::new(name, Arc::new(ca))?);
        let mut config = ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS13])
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
        let Self {
            listener,
            identity,
            acceptor,
        } = self;
        let renew = async {
            let mut delay = ROTATE_AFTER;
            loop {
                tokio::time::sleep(delay).await;
                delay = identity.rotate_and_next_delay();
            }
        };
        tokio::select! {
            result = server.serve_transport(listener, Some(acceptor)) => result,
            result = renew => result,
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
    fn failed_rotation_keeps_identity_and_retries_in_five_minutes() {
        crate::ensure_crypto_provider();
        let mut identity =
            Identity::new("localhost".into(), Arc::new(generate_root_ca().unwrap())).unwrap();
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
        let hash = format!(
            "{:x}",
            Sha256::digest(initial.identity.ca.certificate_der().unwrap().as_ref())
        );
        let first_port = initial.listener.local_addr().unwrap().port();
        let unconfigured = tokio::spawn(async move {
            initial
                .serve(&ProxyServer::new(ProxyConfig::default()))
                .await
        });
        let endpoint = format!("https://127.0.0.1:{first_port}?ca-sha256={hash}");
        let denied = tunnel(&endpoint, "localhost", 443).await.unwrap_err();
        assert!(denied.to_string().contains("407"), "{denied}");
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
        let err = tunnel(&format!("https://{endpoint}"), "127.0.0.1", target)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("407"), "{err}");
        let bad_pin = rule.replace(&hash, &"0".repeat(64));
        assert!(tunnel(&bad_pin, "127.0.0.1", target).await.is_err());
        let mut first = tunnel(&rule, "127.0.0.1", target).await.unwrap();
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
        let _next = tunnel(&rule, "127.0.0.1", target).await.unwrap();
        first.write_u8(42).await.unwrap();
        first.flush().await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 42);
        drop(origin);
        assert!(tunnel(&rule, "127.0.0.1", target).await.is_err());
        server.abort();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
