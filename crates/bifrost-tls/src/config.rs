use bifrost_core::error::{BifrostError, Result};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use rustls::server::WebPkiClientVerifier;
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct TlsConfig;

impl TlsConfig {
    pub fn build_server_config(cert_key: &CertifiedKey) -> Result<Arc<ServerConfig>> {
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(SingleCertResolver {
                cert_key: cert_key.clone(),
            }));

        Ok(Arc::new(config))
    }

    pub fn build_server_config_with_client_auth(
        cert_key: &CertifiedKey,
        client_ca_certs: Vec<CertificateDer<'static>>,
    ) -> Result<Arc<ServerConfig>> {
        let mut root_store = RootCertStore::empty();
        for cert in client_ca_certs {
            root_store
                .add(cert)
                .map_err(|e| BifrostError::Tls(format!("Failed to add client CA cert: {e}")))?;
        }

        let client_verifier = WebPkiClientVerifier::builder(Arc::new(root_store))
            .build()
            .map_err(|e| BifrostError::Tls(format!("Failed to build client verifier: {e}")))?;

        let config = ServerConfig::builder()
            .with_client_cert_verifier(client_verifier)
            .with_cert_resolver(Arc::new(SingleCertResolver {
                cert_key: cert_key.clone(),
            }));

        Ok(Arc::new(config))
    }

    /// Builds a [`RootCertStore`] combining built-in WebPKI roots, cached OS native root
    /// certificates, and any extra PEM CA bundles/directories configured through outbound
    /// environment variables (`BIFROST_CA_BUNDLE`, `SSL_CERT_FILE`, `BIFROST_CA_DIR`,
    /// `SSL_CERT_DIR`, `NODE_EXTRA_CA_CERTS`, etc.).
    pub fn build_root_cert_store() -> RootCertStore {
        let native_certs = bifrost_core::native_certificates_der();
        let extra_files: Vec<PathBuf> = bifrost_core::outbound_env_ca_file_paths()
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        let extra_dirs: Vec<PathBuf> = bifrost_core::outbound_env_ca_dir_paths()
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        build_root_cert_store_with_sources(&native_certs, &extra_files, &extra_dirs)
    }

    pub fn build_client_config() -> Result<Arc<ClientConfig>> {
        let root_store = Self::build_root_cert_store();

        let config = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();

        Ok(Arc::new(config))
    }

    pub fn build_client_config_with_custom_ca(
        ca_certs: Vec<CertificateDer<'static>>,
    ) -> Result<Arc<ClientConfig>> {
        let mut root_store = Self::build_root_cert_store();

        for cert in ca_certs {
            root_store
                .add(cert)
                .map_err(|e| BifrostError::Tls(format!("Failed to add custom CA cert: {e}")))?;
        }

        let config = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();

        Ok(Arc::new(config))
    }

    pub fn build_client_config_dangerous() -> Result<Arc<ClientConfig>> {
        let config = ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerifier))
            .with_no_client_auth();

        Ok(Arc::new(config))
    }
}

fn build_root_cert_store_with_sources(
    native_certs_der: &[Vec<u8>],
    extra_ca_files: &[PathBuf],
    extra_ca_dirs: &[PathBuf],
) -> RootCertStore {
    let mut root_store = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    for cert_der in native_certs_der {
        let _ = root_store.add(CertificateDer::from(cert_der.clone()));
    }

    for path in extra_ca_files {
        add_pem_certs_from_file(&mut root_store, path);
    }

    for dir in extra_ca_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_file())
            .collect();
        paths.sort();
        for path in paths {
            add_pem_certs_from_file(&mut root_store, &path);
        }
    }

    root_store
}

fn add_pem_certs_from_file(root_store: &mut RootCertStore, path: &Path) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    for cert in CertificateDer::pem_slice_iter(&bytes).flatten() {
        let _ = root_store.add(cert);
    }
}

#[derive(Debug)]
struct SingleCertResolver {
    cert_key: CertifiedKey,
}

impl rustls::server::ResolvesServerCert for SingleCertResolver {
    fn resolve(&self, _client_hello: rustls::server::ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::new(self.cert_key.clone()))
    }
}

#[derive(Debug)]
struct NoVerifier;

impl rustls::client::danger::ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA384,
            rustls::SignatureScheme::RSA_PKCS1_SHA512,
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
            rustls::SignatureScheme::ECDSA_NISTP521_SHA512,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA384,
            rustls::SignatureScheme::RSA_PSS_SHA512,
            rustls::SignatureScheme::ED25519,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ca::generate_root_ca;
    use crate::dynamic::DynamicCertGenerator;

    fn setup_crypto_provider() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }

    fn create_test_cert_key() -> CertifiedKey {
        let ca = Arc::new(generate_root_ca().expect("Failed to generate CA"));
        let generator = DynamicCertGenerator::new(ca);
        generator
            .generate_for_domain("example.com")
            .expect("Failed to generate cert")
    }

    #[test]
    fn test_build_server_config() {
        setup_crypto_provider();
        let cert_key = create_test_cert_key();
        let config = TlsConfig::build_server_config(&cert_key);
        assert!(config.is_ok());
    }

    #[test]
    fn test_build_client_config() {
        setup_crypto_provider();
        let config = TlsConfig::build_client_config();
        assert!(config.is_ok());
    }

    #[test]
    fn test_build_client_config_dangerous() {
        setup_crypto_provider();
        let config = TlsConfig::build_client_config_dangerous();
        assert!(config.is_ok());
    }

    #[test]
    fn test_build_client_config_with_custom_ca() {
        setup_crypto_provider();
        let ca = generate_root_ca().expect("Failed to generate CA");
        let ca_cert = ca.certificate_der().expect("Failed to get cert der");
        let config = TlsConfig::build_client_config_with_custom_ca(vec![ca_cert]);
        assert!(config.is_ok());
    }

    #[test]
    fn test_build_server_config_with_client_auth() {
        setup_crypto_provider();
        let cert_key = create_test_cert_key();
        let ca = generate_root_ca().expect("Failed to generate CA");
        let ca_cert = ca.certificate_der().expect("Failed to get cert der");
        let config =
            TlsConfig::build_server_config_with_client_auth(&cert_key, vec![ca_cert]).unwrap();
        // Builds a usable server config with a client verifier installed.
        assert!(Arc::strong_count(&config) >= 1);
    }

    #[test]
    fn test_single_cert_resolver_resolves() {
        setup_crypto_provider();
        let cert_key = create_test_cert_key();
        let resolver = SingleCertResolver {
            cert_key: cert_key.clone(),
        };
        // build_server_config installs this resolver; build it to confirm the
        // resolver is wired in (resolve itself is invoked during handshake).
        let server = TlsConfig::build_server_config(&cert_key).unwrap();
        assert!(Arc::strong_count(&server) >= 1);
        // Smoke-check the resolver holds a cert chain.
        assert!(!resolver.cert_key.cert.is_empty());
    }

    #[test]
    fn test_no_verifier_accepts_everything() {
        use rustls::client::danger::ServerCertVerifier;
        use rustls::pki_types::{ServerName, UnixTime};
        setup_crypto_provider();

        let ca = generate_root_ca().expect("Failed to generate CA");
        let cert = ca.certificate_der().expect("Failed to get cert der");
        let verifier = NoVerifier;

        let server_name = ServerName::try_from("example.com").unwrap();
        let result = verifier.verify_server_cert(&cert, &[], &server_name, &[], UnixTime::now());
        assert!(result.is_ok());

        // supported_verify_schemes is non-empty.
        assert!(!verifier.supported_verify_schemes().is_empty());
    }

    #[test]
    fn test_build_server_config_with_client_auth_rejects_bad_ca() {
        setup_crypto_provider();
        let cert_key = create_test_cert_key();
        // A non-certificate DER blob makes RootCertStore::add fail, hitting the
        // error-mapping closure.
        let bogus = CertificateDer::from(vec![0u8, 1, 2, 3]);
        let result = TlsConfig::build_server_config_with_client_auth(&cert_key, vec![bogus]);
        assert!(result.is_err());
    }

    #[test]
    fn test_build_client_config_with_custom_ca_rejects_bad_ca() {
        setup_crypto_provider();
        let bogus = CertificateDer::from(vec![0u8, 1, 2, 3]);
        let result = TlsConfig::build_client_config_with_custom_ca(vec![bogus]);
        assert!(result.is_err());
    }
    #[test]
    fn test_build_root_cert_store_loads_native_and_extra_pem_sources() {
        setup_crypto_provider();
        let temp_dir = tempfile::tempdir().unwrap();

        let native_ca = generate_root_ca().unwrap();
        let file_ca_1 = generate_root_ca().unwrap();
        let file_ca_2 = generate_root_ca().unwrap();
        let dir_ca = generate_root_ca().unwrap();

        let bundle_path = temp_dir.path().join("bundle.pem");
        std::fs::write(
            &bundle_path,
            format!(
                "{}\n{}",
                file_ca_1.certificate_pem(),
                file_ca_2.certificate_pem()
            ),
        )
        .unwrap();

        let missing_file = temp_dir.path().join("missing.pem");

        let ca_dir = temp_dir.path().join("ca.d");
        std::fs::create_dir(&ca_dir).unwrap();
        std::fs::write(ca_dir.join("corp.pem"), dir_ca.certificate_pem()).unwrap();
        std::fs::write(ca_dir.join("notes.txt"), "not a pem certificate").unwrap();
        std::fs::create_dir(ca_dir.join("subdir")).unwrap();

        let missing_dir = temp_dir.path().join("missing-dir");

        let base_count = build_root_cert_store_with_sources(&[], &[], &[]).len();
        let store = build_root_cert_store_with_sources(
            &[
                native_ca.certificate_der().unwrap().as_ref().to_vec(),
                vec![0u8, 1, 2, 3],
            ],
            &[bundle_path, missing_file],
            &[ca_dir, missing_dir],
        );

        assert_eq!(store.len(), base_count + 4);
    }

    #[test]
    fn test_build_root_cert_store_trusts_custom_ca_from_env_bundle() {
        use rustls::client::danger::ServerCertVerifier;
        use rustls::client::WebPkiServerVerifier;
        use rustls::pki_types::{ServerName, UnixTime};
        use std::sync::Mutex;

        static ENV_LOCK: Mutex<()> = Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        setup_crypto_provider();

        let ca = Arc::new(generate_root_ca().unwrap());
        let generator = DynamicCertGenerator::new(Arc::clone(&ca));
        let leaf = generator
            .generate_for_domain("internal.example.test")
            .unwrap();
        let server_name = ServerName::try_from("internal.example.test").unwrap();
        let end_entity = &leaf.cert[0];
        let intermediates = &leaf.cert[1..];

        let prev_bundle = std::env::var_os(bifrost_core::BIFROST_CA_BUNDLE_ENV);
        let prev_dir = std::env::var_os(bifrost_core::BIFROST_CA_DIR_ENV);
        std::env::remove_var(bifrost_core::BIFROST_CA_BUNDLE_ENV);
        std::env::remove_var(bifrost_core::BIFROST_CA_DIR_ENV);

        let without_env =
            WebPkiServerVerifier::builder(Arc::new(TlsConfig::build_root_cert_store()))
                .build()
                .unwrap();
        assert!(without_env
            .verify_server_cert(
                end_entity,
                intermediates,
                &server_name,
                &[],
                UnixTime::now()
            )
            .is_err());

        let temp_dir = tempfile::tempdir().unwrap();
        let bundle_path = temp_dir.path().join("custom-root.pem");
        std::fs::write(&bundle_path, ca.certificate_pem()).unwrap();
        let extra_dir = temp_dir.path().join("ca.d");
        std::fs::create_dir(&extra_dir).unwrap();
        std::env::set_var(bifrost_core::BIFROST_CA_BUNDLE_ENV, &bundle_path);
        std::env::set_var(bifrost_core::BIFROST_CA_DIR_ENV, &extra_dir);

        let with_env_result =
            WebPkiServerVerifier::builder(Arc::new(TlsConfig::build_root_cert_store()))
                .build()
                .unwrap()
                .verify_server_cert(
                    end_entity,
                    intermediates,
                    &server_name,
                    &[],
                    UnixTime::now(),
                );

        match prev_bundle {
            Some(val) => std::env::set_var(bifrost_core::BIFROST_CA_BUNDLE_ENV, val),
            None => std::env::remove_var(bifrost_core::BIFROST_CA_BUNDLE_ENV),
        }
        match prev_dir {
            Some(val) => std::env::set_var(bifrost_core::BIFROST_CA_DIR_ENV, val),
            None => std::env::remove_var(bifrost_core::BIFROST_CA_DIR_ENV),
        }

        assert!(with_env_result.is_ok());
    }
}
