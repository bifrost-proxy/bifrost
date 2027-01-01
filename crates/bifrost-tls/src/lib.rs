mod admin_identity;
pub use admin_identity::admin_server_config;
pub mod ca;
pub mod cache;
pub mod config;
pub mod dynamic;
pub mod install;
mod pinned;
pub mod sni;

pub use ca::{
    ensure_valid_ca, generate_root_ca, load_root_ca, parse_cert_info, save_root_ca,
    validate_ca_files, CertInfo, CertificateAuthority,
};
pub use cache::{CertCache, ServerConfigCache};
pub use config::TlsConfig;
pub use dynamic::DynamicCertGenerator;
pub use install::{get_platform_name, CertInstaller, CertStatus, CertSystemInfo};
pub use pinned::ProxyPin;
pub use sni::{build_sni_server_config, SniResolver};

pub use rustls;
pub use rustls::pki_types;
pub use rustls::sign::CertifiedKey;

pub fn init_crypto_provider() {
    // ECH enables the AWS-LC HPKE suites alongside ring. Rustls cannot
    // infer a default provider when both backends are present. Honor a
    // provider already installed by an embedding application.
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// Respect an embedding application's provider, including its signature algorithms.
pub fn crypto_provider() -> std::sync::Arc<rustls::crypto::CryptoProvider> {
    init_crypto_provider();
    rustls::crypto::CryptoProvider::get_default()
        .expect("provider initialized")
        .clone()
}

pub fn client_config_builder() -> rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier>
{
    rustls::ClientConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("provider supports default TLS versions")
}

pub fn server_config_builder() -> rustls::ConfigBuilder<rustls::ServerConfig, rustls::WantsVerifier>
{
    rustls::ServerConfig::builder_with_provider(crypto_provider())
        .with_safe_default_protocol_versions()
        .expect("provider supports default TLS versions")
}
