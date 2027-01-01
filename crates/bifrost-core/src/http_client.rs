use std::collections::HashSet;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, RwLock};

pub const BIFROST_CA_BUNDLE_ENV: &str = "BIFROST_CA_BUNDLE";
pub const BIFROST_CA_DIR_ENV: &str = "BIFROST_CA_DIR";
pub const BIFROST_UNSAFE_SSL_ENV: &str = "BIFROST_UNSAFE_SSL";
pub const BIFROST_USE_NATIVE_CERTS_ENV: &str = "BIFROST_USE_NATIVE_CERTS";
pub const GITHUB_CA_BUNDLE_ENV: &str = "BIFROST_GITHUB_CA_BUNDLE";
pub const GITHUB_CA_DIR_ENV: &str = "BIFROST_GITHUB_CA_DIR";
pub const GITHUB_UNSAFE_SSL_ENV: &str = "BIFROST_GITHUB_UNSAFE_SSL";
pub const REMOTE_RELAY_CA_BUNDLE_ENV: &str = "BIFROST_REMOTE_RELAY_CA_BUNDLE";
pub const REMOTE_RELAY_HEADERS_ENV: &str = "BIFROST_REMOTE_RELAY_HEADERS";
pub const REMOTE_UNSAFE_SSL_ENV: &str = "BIFROST_REMOTE_UNSAFE_SSL";
pub const UPGRADE_CA_BUNDLE_ENV: &str = "BIFROST_UPGRADE_CA_BUNDLE";
pub const UPGRADE_CA_DIR_ENV: &str = "BIFROST_UPGRADE_CA_DIR";
pub const UPGRADE_UNSAFE_SSL_ENV: &str = "BIFROST_UPGRADE_UNSAFE_SSL";
#[cfg(test)]
const COMMON_CA_FILE_ENVS: &[&str] = &[
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
    "PIP_CERT",
    "NPM_CONFIG_CAFILE",
    "npm_config_cafile",
    "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
];
#[cfg(test)]
const COMMON_CA_DIR_ENVS: &[&str] = &["SSL_CERT_DIR"];

#[derive(Debug, Clone, Copy)]
struct TlsTrustProfile {
    name: &'static str,
    ca_file_envs: &'static [&'static str],
    ca_dir_envs: &'static [&'static str],
    unsafe_ssl_envs: &'static [&'static str],
}

const REMOTE_RELAY_CA_FILE_ENVS: &[&str] = &[
    REMOTE_RELAY_CA_BUNDLE_ENV,
    BIFROST_CA_BUNDLE_ENV,
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
    "PIP_CERT",
    "NPM_CONFIG_CAFILE",
    "npm_config_cafile",
    "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
];
const REMOTE_RELAY_CA_DIR_ENVS: &[&str] = &[BIFROST_CA_DIR_ENV, "SSL_CERT_DIR"];
const REMOTE_RELAY_UNSAFE_SSL_ENVS: &[&str] = &[REMOTE_UNSAFE_SSL_ENV, BIFROST_UNSAFE_SSL_ENV];

const GITHUB_CA_FILE_ENVS: &[&str] = &[
    GITHUB_CA_BUNDLE_ENV,
    UPGRADE_CA_BUNDLE_ENV,
    BIFROST_CA_BUNDLE_ENV,
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
    "PIP_CERT",
    "NPM_CONFIG_CAFILE",
    "npm_config_cafile",
    "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
];
const GITHUB_CA_DIR_ENVS: &[&str] = &[
    GITHUB_CA_DIR_ENV,
    UPGRADE_CA_DIR_ENV,
    BIFROST_CA_DIR_ENV,
    "SSL_CERT_DIR",
];
const GITHUB_UNSAFE_SSL_ENVS: &[&str] = &[
    GITHUB_UNSAFE_SSL_ENV,
    UPGRADE_UNSAFE_SSL_ENV,
    BIFROST_UNSAFE_SSL_ENV,
];
const OUTBOUND_CA_FILE_ENVS: &[&str] = &[
    BIFROST_CA_BUNDLE_ENV,
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "NODE_EXTRA_CA_CERTS",
    "GIT_SSL_CAINFO",
    "AWS_CA_BUNDLE",
    "PIP_CERT",
    "NPM_CONFIG_CAFILE",
    "npm_config_cafile",
    "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
];
const OUTBOUND_CA_DIR_ENVS: &[&str] = &[BIFROST_CA_DIR_ENV, "SSL_CERT_DIR"];
const OUTBOUND_UNSAFE_SSL_ENVS: &[&str] = &[BIFROST_UNSAFE_SSL_ENV];

const REMOTE_RELAY_TRUST_PROFILE: TlsTrustProfile = TlsTrustProfile {
    name: "remote relay",
    ca_file_envs: REMOTE_RELAY_CA_FILE_ENVS,
    ca_dir_envs: REMOTE_RELAY_CA_DIR_ENVS,
    unsafe_ssl_envs: REMOTE_RELAY_UNSAFE_SSL_ENVS,
};

const GITHUB_TRUST_PROFILE: TlsTrustProfile = TlsTrustProfile {
    name: "GitHub",
    ca_file_envs: GITHUB_CA_FILE_ENVS,
    ca_dir_envs: GITHUB_CA_DIR_ENVS,
    unsafe_ssl_envs: GITHUB_UNSAFE_SSL_ENVS,
};

const OUTBOUND_TRUST_PROFILE: TlsTrustProfile = TlsTrustProfile {
    name: "outbound",
    ca_file_envs: OUTBOUND_CA_FILE_ENVS,
    ca_dir_envs: OUTBOUND_CA_DIR_ENVS,
    unsafe_ssl_envs: OUTBOUND_UNSAFE_SSL_ENVS,
};

#[derive(Default)]
struct SharedHttpClientCache {
    state: RwLock<Option<(u64, Arc<reqwest::Client>)>>,
    refresh_lock: Mutex<()>,
}

impl SharedHttpClientCache {
    fn get_or_build(
        &self,
        generation: u64,
        build: impl FnOnce() -> Result<reqwest::Client, reqwest::Error>,
    ) -> Result<Arc<reqwest::Client>, reqwest::Error> {
        if let Some(client) = self.client_for_generation(generation) {
            return Ok(client);
        }
        let _guard = self
            .refresh_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(client) = self.client_for_generation(generation) {
            return Ok(client);
        }
        let client = Arc::new(build()?);
        *self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some((generation, Arc::clone(&client)));
        Ok(client)
    }

    fn client_for_generation(&self, generation: u64) -> Option<Arc<reqwest::Client>> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .filter(|(cached_generation, _)| *cached_generation == generation)
            .map(|(_, client)| Arc::clone(client))
    }
}

static OUTBOUND_HTTP_CLIENT: LazyLock<SharedHttpClientCache> =
    LazyLock::new(SharedHttpClientCache::default);

// reqwest 0.13's platform verifier does not load SSL_CERT_FILE on every
// platform. Preserve the former WebPKI + rustls-native-certs trust policy.
fn direct_roots() -> impl Iterator<Item = reqwest::Certificate> {
    webpki_certs().chain(parse_native_root_certificates(
        &crate::native_certificates_der(),
    ))
}

pub fn direct_reqwest_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .tls_certs_only(direct_roots())
}

pub fn direct_sse_reqwest_client_builder() -> reqwest::ClientBuilder {
    direct_reqwest_client_builder()
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
}

pub fn direct_blocking_reqwest_client_builder() -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .tls_certs_only(direct_roots())
}

/// Blocking client builder for plaintext HTTP (e.g. loopback Admin API) that avoids
/// loading OS/Keychain native root certificates on client construction.
pub fn direct_blocking_plaintext_reqwest_client_builder() -> reqwest::blocking::ClientBuilder {
    webpki_blocking_client_builder()
}

pub fn remote_relay_uses_native_certs_eagerly() -> bool {
    should_eagerly_load_native_certs(REMOTE_RELAY_TRUST_PROFILE)
        || crate::native_cert_cache::cached_native_certificate_generation().is_some()
}

pub fn remote_relay_reqwest_client_builder() -> reqwest::ClientBuilder {
    remote_relay_client_builder_with_generation(false).0
}

pub fn remote_relay_reqwest_client_builder_with_native_certs() -> reqwest::ClientBuilder {
    trusted_reqwest_client_builder(REMOTE_RELAY_TRUST_PROFILE)
}

pub fn remote_relay_sse_reqwest_client_builder() -> reqwest::ClientBuilder {
    remote_relay_reqwest_client_builder()
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
}

pub fn remote_relay_sse_reqwest_client_builder_with_native_certs() -> reqwest::ClientBuilder {
    remote_relay_reqwest_client_builder_with_native_certs()
        .no_gzip()
        .no_brotli()
        .no_zstd()
        .no_deflate()
}

pub fn github_reqwest_client_builder() -> reqwest::ClientBuilder {
    trusted_reqwest_client_builder(GITHUB_TRUST_PROFILE)
}

pub fn github_blocking_reqwest_client_builder() -> reqwest::blocking::ClientBuilder {
    trusted_blocking_reqwest_client_builder(GITHUB_TRUST_PROFILE)
}

pub fn outbound_reqwest_client_builder() -> reqwest::ClientBuilder {
    trusted_reqwest_client_builder(OUTBOUND_TRUST_PROFILE)
}

/// Returns the shared outbound client for the current native trust-store generation.
pub fn outbound_reqwest_client() -> Result<Arc<reqwest::Client>, reqwest::Error> {
    let (certificates, generation) =
        crate::native_cert_cache::native_certificates_der_with_generation();
    OUTBOUND_HTTP_CLIENT.get_or_build(generation, || {
        trusted_reqwest_client_builder_with_native(OUTBOUND_TRUST_PROFILE, &certificates).build()
    })
}

pub fn outbound_blocking_reqwest_client_builder() -> reqwest::blocking::ClientBuilder {
    trusted_blocking_reqwest_client_builder(OUTBOUND_TRUST_PROFILE)
}

pub fn load_reqwest_certificate(path: &Path) -> std::result::Result<reqwest::Certificate, String> {
    let pem = std::fs::read(path).map_err(|error| format!("read CA certificate: {error}"))?;
    reqwest::Certificate::from_pem(&pem).map_err(|error| format!("parse CA certificate: {error}"))
}

pub fn load_reqwest_certificate_bundle(
    path: &Path,
) -> std::result::Result<Vec<reqwest::Certificate>, String> {
    let pem = std::fs::read(path).map_err(|error| format!("read CA certificate: {error}"))?;
    reqwest::Certificate::from_pem_bundle(&pem)
        .map_err(|error| format!("parse CA certificate bundle: {error}"))
}

pub fn format_reqwest_error(error: &reqwest::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(error) = source {
        let detail = error.to_string();
        if !message.contains(&detail) {
            message.push_str(": ");
            message.push_str(&detail);
        }
        source = error.source();
    }
    message
}

pub fn is_unknown_ca_tls_error(error: &reqwest::Error) -> bool {
    is_unknown_ca_error_message(&format_reqwest_error(error))
}

fn is_unknown_ca_error_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("unknownissuer")
        || lower.contains("unknown issuer")
        || lower.contains("unknown ca")
        || lower.contains("unknown_ca")
        || lower.contains("invalid peer certificate")
        || lower.contains("certificate verify failed")
        || lower.contains("self signed certificate")
        || lower.contains("self-signed certificate")
        || lower.contains("untrusted")
}

pub fn proxied_reqwest_client_builder(
    proxy_url: &str,
    ca_cert_path: Option<&Path>,
) -> std::result::Result<reqwest::ClientBuilder, String> {
    let proxy = reqwest::Proxy::all(proxy_url)
        .map_err(|error| format!("invalid proxy URL '{proxy_url}': {error}"))?;
    let mut builder = direct_reqwest_client_builder().proxy(proxy);
    if let Some(path) = ca_cert_path {
        match load_reqwest_certificate(path) {
            Ok(cert) => {
                builder = builder.add_root_certificate(cert);
            }
            Err(error) => {
                tracing::warn!(
                    proxy_url = %proxy_url,
                    ca_cert_path = %path.display(),
                    error = %error,
                    "proxied HTTP client could not load CA; TLS-intercepted HTTPS requests may fail"
                );
            }
        }
    }
    Ok(builder)
}

/// Start from a fresh builder. reqwest's tls_certs_only appends to any
/// explicit roots already present, so it cannot narrow a direct client.
pub fn webpki_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .tls_certs_only(webpki_certs())
}

/// The official upgrade manifest must never inherit local CA overrides.
pub fn webpki_blocking_client_builder() -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::Client::builder()
        .no_proxy()
        .tls_certs_only(webpki_certs())
}

fn webpki_certs() -> impl Iterator<Item = reqwest::Certificate> {
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .map(|der| reqwest::Certificate::from_der(der.as_ref()).expect("bundled WebPKI root"))
}

pub fn direct_ureq_agent_builder() -> crate::admin_http::AgentBuilder {
    crate::admin_http::AgentBuilder::default()
}

pub fn direct_ureq_agent() -> crate::admin_http::Agent {
    direct_ureq_agent_builder().build()
}

fn trusted_reqwest_client_builder(profile: TlsTrustProfile) -> reqwest::ClientBuilder {
    let certificates = crate::native_certificates_der();
    trusted_reqwest_client_builder_with_native_options(profile, &certificates, true)
}

/// Return the generation from the same snapshot used to build this client.
/// A cold WebPKI-only client has no dependency on native roots.
pub fn remote_relay_client_builder_with_generation(
    force_native: bool,
) -> (reqwest::ClientBuilder, Option<u64>) {
    let profile = REMOTE_RELAY_TRUST_PROFILE;
    let snapshot = if force_native || should_eagerly_load_native_certs(profile) {
        Some(crate::native_cert_cache::native_certificates_der_with_generation())
    } else {
        crate::native_cert_cache::cached_native_snapshot()
    };
    match snapshot {
        Some((certificates, generation)) => (
            trusted_reqwest_client_builder_with_native(profile, &certificates),
            Some(generation),
        ),
        None => (
            trusted_reqwest_client_builder_with_native_options(profile, &[], false),
            None,
        ),
    }
}

fn trusted_reqwest_client_builder_with_native(
    profile: TlsTrustProfile,
    certificates: &[Vec<u8>],
) -> reqwest::ClientBuilder {
    trusted_reqwest_client_builder_with_native_options(profile, certificates, true)
}

fn trusted_reqwest_client_builder_with_native_options(
    profile: TlsTrustProfile,
    certificates: &[Vec<u8>],
    include_system_ca_probe: bool,
) -> reqwest::ClientBuilder {
    let mut builder = webpki_client_builder();
    if !certificates.is_empty() {
        builder = add_native_root_certificates(builder, certificates, profile);
    }
    let builder = add_extra_root_certificates(builder, profile, include_system_ca_probe);
    if unsafe_ssl_from_env(profile) {
        builder.tls_danger_accept_invalid_certs(true)
    } else {
        builder
    }
}

fn should_eagerly_load_native_certs(profile: TlsTrustProfile) -> bool {
    if let Some(explicit) = parse_env_bool(BIFROST_USE_NATIVE_CERTS_ENV, profile) {
        return explicit;
    }
    has_custom_ca_env(profile)
}

fn has_custom_ca_env(profile: TlsTrustProfile) -> bool {
    profile
        .ca_file_envs
        .iter()
        .chain(profile.ca_dir_envs.iter())
        .any(|env_name| {
            std::env::var_os(env_name)
                .map(|value| !value.to_string_lossy().trim().is_empty())
                .unwrap_or(false)
        })
}

fn parse_env_bool(env_name: &str, profile: TlsTrustProfile) -> Option<bool> {
    let raw = std::env::var_os(env_name)?;
    let value = raw.to_string_lossy();
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => {
            tracing::warn!(
                env = env_name,
                value = trimmed,
                trust_profile = profile.name,
                "ignoring unrecognized boolean TLS environment value"
            );
            None
        }
    }
}

fn trusted_blocking_reqwest_client_builder(
    profile: TlsTrustProfile,
) -> reqwest::blocking::ClientBuilder {
    let builder = add_blocking_native_root_certificates(webpki_blocking_client_builder(), profile);
    let builder = add_blocking_extra_root_certificates(builder, profile);
    if unsafe_ssl_from_env(profile) {
        builder.tls_danger_accept_invalid_certs(true)
    } else {
        builder
    }
}

fn add_native_root_certificates(
    mut builder: reqwest::ClientBuilder,
    certificates_der: &[Vec<u8>],
    profile: TlsTrustProfile,
) -> reqwest::ClientBuilder {
    let certificates = parse_native_root_certificates(certificates_der);
    let added = certificates.len();
    for certificate in certificates {
        builder = builder.add_root_certificate(certificate);
    }
    tracing::trace!(
        cert_count = added,
        trust_profile = profile.name,
        "added cached native certificates to HTTP client"
    );
    builder
}

fn add_blocking_native_root_certificates(
    mut builder: reqwest::blocking::ClientBuilder,
    profile: TlsTrustProfile,
) -> reqwest::blocking::ClientBuilder {
    let certificates = crate::native_certificates_der();
    let certificates = parse_native_root_certificates(&certificates);
    let added = certificates.len();
    for certificate in certificates {
        builder = builder.add_root_certificate(certificate);
    }
    tracing::trace!(
        cert_count = added,
        trust_profile = profile.name,
        "added cached native certificates to blocking HTTP client"
    );
    builder
}

fn parse_native_root_certificates(certificates_der: &[Vec<u8>]) -> Vec<reqwest::Certificate> {
    certificates_der
        .iter()
        .filter_map(|certificate_der| reqwest::Certificate::from_der(certificate_der).ok())
        .collect()
}

fn add_extra_root_certificates(
    mut builder: reqwest::ClientBuilder,
    profile: TlsTrustProfile,
    include_system_ca_probe: bool,
) -> reqwest::ClientBuilder {
    let ca_files = if include_system_ca_probe {
        ca_file_paths_from_env(profile)
    } else {
        explicit_ca_file_paths_from_env(profile)
    };
    for (source, path) in ca_files {
        match load_reqwest_certificate_bundle(&path) {
            Ok(certs) => {
                let count = certs.len();
                for cert in certs {
                    builder = builder.add_root_certificate(cert);
                }
                tracing::debug!(
                    env = source,
                    ca_cert_path = %path.display(),
                    cert_count = count,
                    trust_profile = profile.name,
                    "loaded extra CA bundle"
                );
            }
            Err(error) => {
                tracing::warn!(
                    env = source,
                    ca_cert_path = %path.display(),
                    error = %error,
                    trust_profile = profile.name,
                    "HTTP client could not load extra CA bundle"
                );
            }
        }
    }

    let ca_dirs = if include_system_ca_probe {
        ca_dir_paths_from_env(profile)
    } else {
        explicit_ca_dir_paths_from_env(profile)
    };
    for (source, dir) in ca_dirs {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(
                    env = source,
                    ca_cert_dir = %dir.display(),
                    error = %error,
                    trust_profile = profile.name,
                    "HTTP client could not read extra CA directory"
                );
                continue;
            }
        };
        let mut paths = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_file())
            .collect::<Vec<_>>();
        paths.sort();
        for path in paths {
            match load_reqwest_certificate_bundle(&path) {
                Ok(certs) => {
                    let count = certs.len();
                    for cert in certs {
                        builder = builder.add_root_certificate(cert);
                    }
                    tracing::debug!(
                        env = source,
                        ca_cert_path = %path.display(),
                        cert_count = count,
                        trust_profile = profile.name,
                        "loaded extra CA bundle from directory"
                    );
                }
                Err(error) => {
                    tracing::debug!(
                        env = source,
                        ca_cert_path = %path.display(),
                        error = %error,
                        trust_profile = profile.name,
                        "skipping non-PEM file in CA directory"
                    );
                }
            }
        }
    }

    builder
}

fn add_blocking_extra_root_certificates(
    mut builder: reqwest::blocking::ClientBuilder,
    profile: TlsTrustProfile,
) -> reqwest::blocking::ClientBuilder {
    for (source, path) in ca_file_paths_from_env(profile) {
        match load_reqwest_certificate_bundle(&path) {
            Ok(certs) => {
                let count = certs.len();
                for cert in certs {
                    builder = builder.add_root_certificate(cert);
                }
                tracing::debug!(
                    env = source,
                    ca_cert_path = %path.display(),
                    cert_count = count,
                    trust_profile = profile.name,
                    "loaded extra CA bundle"
                );
            }
            Err(error) => {
                tracing::warn!(
                    env = source,
                    ca_cert_path = %path.display(),
                    error = %error,
                    trust_profile = profile.name,
                    "HTTP client could not load extra CA bundle"
                );
            }
        }
    }

    for (source, dir) in ca_dir_paths_from_env(profile) {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(
                    env = source,
                    ca_cert_dir = %dir.display(),
                    error = %error,
                    trust_profile = profile.name,
                    "HTTP client could not read extra CA directory"
                );
                continue;
            }
        };
        let mut paths = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_file())
            .collect::<Vec<_>>();
        paths.sort();
        for path in paths {
            match load_reqwest_certificate_bundle(&path) {
                Ok(certs) => {
                    let count = certs.len();
                    for cert in certs {
                        builder = builder.add_root_certificate(cert);
                    }
                    tracing::debug!(
                        env = source,
                        ca_cert_path = %path.display(),
                        cert_count = count,
                        trust_profile = profile.name,
                        "loaded extra CA bundle from directory"
                    );
                }
                Err(error) => {
                    tracing::debug!(
                        env = source,
                        ca_cert_path = %path.display(),
                        error = %error,
                        trust_profile = profile.name,
                        "skipping non-PEM file in CA directory"
                    );
                }
            }
        }
    }

    builder
}

#[cfg(test)]
fn remote_relay_ca_file_paths_from_env() -> Vec<(String, PathBuf)> {
    ca_file_paths_from_env(REMOTE_RELAY_TRUST_PROFILE)
}

#[cfg(test)]
fn github_ca_file_paths_from_env() -> Vec<(String, PathBuf)> {
    ca_file_paths_from_env(GITHUB_TRUST_PROFILE)
}

#[cfg(test)]
fn outbound_ca_file_paths_from_env() -> Vec<(String, PathBuf)> {
    ca_file_paths_from_env(OUTBOUND_TRUST_PROFILE)
}

#[cfg(test)]
#[allow(dead_code)]
fn remote_relay_ca_dir_paths_from_env() -> Vec<(String, PathBuf)> {
    ca_dir_paths_from_env(REMOTE_RELAY_TRUST_PROFILE)
}

fn explicit_ca_file_paths_from_env(profile: TlsTrustProfile) -> Vec<(String, PathBuf)> {
    let mut paths = Vec::new();
    for env_name in profile.ca_file_envs {
        paths.extend(paths_from_env_var(env_name));
    }
    dedup_existing_paths(paths)
}

fn ca_file_paths_from_env(profile: TlsTrustProfile) -> Vec<(String, PathBuf)> {
    let mut paths = explicit_ca_file_paths_from_env(profile);
    paths.extend(system_ca_file_paths());
    dedup_existing_paths(paths)
}

fn paths_from_env_var(env_name: &str) -> Vec<(String, PathBuf)> {
    let Some(raw) = std::env::var_os(env_name) else {
        return Vec::new();
    };
    std::env::split_paths(&raw)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| (env_name.to_string(), path))
        .collect()
}

fn explicit_ca_dir_paths_from_env(profile: TlsTrustProfile) -> Vec<(String, PathBuf)> {
    let mut paths = Vec::new();
    for env_name in profile.ca_dir_envs {
        paths.extend(paths_from_env_var(env_name));
    }
    dedup_existing_paths(paths)
}

fn ca_dir_paths_from_env(profile: TlsTrustProfile) -> Vec<(String, PathBuf)> {
    let mut paths = explicit_ca_dir_paths_from_env(profile);
    paths.extend(system_ca_dir_paths());
    dedup_existing_paths(paths)
}

fn system_ca_file_paths() -> Vec<(String, PathBuf)> {
    openssl_probe::probe()
        .cert_file
        .into_iter()
        .filter(|path| path.is_file())
        .map(|path| ("system-ca-probe".to_string(), path))
        .collect()
}

fn system_ca_dir_paths() -> Vec<(String, PathBuf)> {
    openssl_probe::probe()
        .cert_dir
        .into_iter()
        .filter(|path| path.is_dir())
        .map(|path| ("system-ca-probe".to_string(), path))
        .collect()
}

fn dedup_existing_paths(paths: Vec<(String, PathBuf)>) -> Vec<(String, PathBuf)> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|(_, path)| path.exists())
        .filter(|(_, path)| seen.insert(path.clone()))
        .collect()
}

#[cfg(test)]
fn remote_relay_unsafe_ssl_from_env() -> bool {
    unsafe_ssl_from_env(REMOTE_RELAY_TRUST_PROFILE)
}

#[cfg(test)]
fn github_unsafe_ssl_from_env() -> bool {
    unsafe_ssl_from_env(GITHUB_TRUST_PROFILE)
}

#[cfg(test)]
fn outbound_unsafe_ssl_from_env() -> bool {
    unsafe_ssl_from_env(OUTBOUND_TRUST_PROFILE)
}

fn unsafe_ssl_from_env(profile: TlsTrustProfile) -> bool {
    for env_name in profile.unsafe_ssl_envs {
        let Some(raw) = std::env::var_os(env_name) else {
            continue;
        };
        let value = raw.to_string_lossy();
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => {
                tracing::warn!(
                    env = *env_name,
                    trust_profile = profile.name,
                    "TLS certificate verification is disabled by environment"
                );
                return true;
            }
            "0" | "false" | "no" | "off" => return false,
            _ => {
                tracing::warn!(
                    env = *env_name,
                    value = trimmed,
                    trust_profile = profile.name,
                    "ignoring unrecognized unsafe SSL environment value"
                );
                continue;
            }
        }
    }
    false
}

pub fn remote_relay_headers_from_env() -> std::result::Result<reqwest::header::HeaderMap, String> {
    let raw = match std::env::var(REMOTE_RELAY_HEADERS_ENV) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return Ok(reqwest::header::HeaderMap::new()),
        Err(error) => return Err(format!("read {REMOTE_RELAY_HEADERS_ENV}: {error}")),
    };
    parse_remote_relay_headers(&raw)
}

pub fn apply_remote_relay_headers(
    mut builder: reqwest::RequestBuilder,
    headers: &reqwest::header::HeaderMap,
) -> reqwest::RequestBuilder {
    for (name, value) in headers.iter() {
        builder = builder.header(name, value);
    }
    builder
}

pub fn parse_remote_relay_headers(
    raw: &str,
) -> std::result::Result<reqwest::header::HeaderMap, String> {
    let mut headers = reqwest::header::HeaderMap::new();
    for (index, pair) in raw.split(',').enumerate() {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let Some((name, value)) = pair.split_once('=') else {
            return Err(format!(
                "{REMOTE_RELAY_HEADERS_ENV} entry #{} must be name=value",
                index + 1
            ));
        };
        let name = name.trim();
        let value = value.trim();
        if name.is_empty() {
            return Err(format!(
                "{REMOTE_RELAY_HEADERS_ENV} entry #{} has empty header name",
                index + 1
            ));
        }
        let header_name =
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                format!(
                    "{REMOTE_RELAY_HEADERS_ENV} entry #{} has invalid header name '{name}': {error}",
                    index + 1
                )
            })?;
        if is_restricted_remote_relay_header(&header_name) {
            return Err(format!(
                "{REMOTE_RELAY_HEADERS_ENV} entry #{} cannot set restricted header '{}'",
                index + 1,
                header_name
            ));
        }
        let header_value =
            reqwest::header::HeaderValue::from_bytes(value.as_bytes()).map_err(|error| {
                format!(
                    "{REMOTE_RELAY_HEADERS_ENV} entry #{} has invalid value for '{}': {error}",
                    index + 1,
                    header_name
                )
            })?;
        headers.insert(header_name, header_value);
    }
    Ok(headers)
}

fn is_restricted_remote_relay_header(name: &reqwest::header::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "authorization" | "cookie" | "host" | "x-bifrost-token"
    )
}

#[cfg(test)]
mod tests;
