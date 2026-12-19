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
    let _ = rustls::crypto::ring::default_provider().install_default();
}
