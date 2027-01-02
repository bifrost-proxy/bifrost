use std::net::SocketAddr;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const ADMIN_PATH_PREFIX: &str = "/_bifrost";
pub const CERT_PUBLIC_PATH_PREFIX: &str = "/_bifrost/public/cert";
pub const MOBILE_PUBLIC_PATH_PREFIX: &str = "/_bifrost/public/mobile";
pub const PROXY_PUBLIC_PATH_PREFIX: &str = "/_bifrost/public/proxy";
pub const TRUST_PROBE_PUBLIC_PATH_PREFIX: &str = "/_bifrost/public/trust-probe";
pub const TRUST_PROBE_SHORT_PUBLIC_PATH: &str = "/_bifrost/tp";
pub const TRUST_PROBE_PROXY_CONFIG_HOST: &str = "bifrost-proxy-check.invalid";
pub const TRUST_PROBE_PROXY_CONFIG_PATH: &str = "/_bifrost/trust-probe/proxy-configured";

#[derive(Debug, Clone)]
pub struct AdminSecurityConfig {
    pub listen_port: u16,
    pub allowed_hosts: Vec<String>,
}

impl AdminSecurityConfig {
    pub fn new(listen_port: u16) -> Self {
        let allowed_hosts = vec![
            format!("127.0.0.1:{}", listen_port),
            format!("localhost:{}", listen_port),
            "127.0.0.1".to_string(),
            "localhost".to_string(),
        ];
        Self {
            listen_port,
            allowed_hosts,
        }
    }
}

pub fn is_cert_public_request<T>(req: &hyper::Request<T>) -> bool {
    is_cert_public_path(req.uri().path())
}

pub fn is_valid_admin_request<T>(
    req: &hyper::Request<T>,
    peer_addr: SocketAddr,
    config: &AdminSecurityConfig,
    allow_remote: bool,
) -> bool {
    let host_header = req
        .headers()
        .get(hyper::header::HOST)
        .map(|h| h.to_str().map_err(|_| ()));
    is_valid_admin_request_parts(
        req.uri().scheme().is_some(),
        req.uri().path(),
        host_header,
        peer_addr,
        config,
        allow_remote,
    )
}

pub fn is_cert_public_path(path: &str) -> bool {
    path.starts_with(CERT_PUBLIC_PATH_PREFIX)
        || path.starts_with(MOBILE_PUBLIC_PATH_PREFIX)
        || path.starts_with(PROXY_PUBLIC_PATH_PREFIX)
        || path.starts_with(TRUST_PROBE_PUBLIC_PATH_PREFIX)
        || path == TRUST_PROBE_SHORT_PUBLIC_PATH
}

pub fn is_allowed_origin(origin: &str) -> bool {
    let origin_lower = origin.to_ascii_lowercase();

    let host = origin_lower
        .strip_prefix("http://")
        .or_else(|| origin_lower.strip_prefix("https://"))
        .or_else(|| origin_lower.strip_prefix("tauri://"))
        .unwrap_or(&origin_lower);

    let host_without_port = if let Some(bracket_end) = host.find(']') {
        let after_bracket = &host[bracket_end + 1..];
        if let Some(rest) = after_bracket.strip_prefix(':') {
            if rest.chars().all(|c| c.is_ascii_digit()) {
                &host[..bracket_end + 1]
            } else {
                host
            }
        } else {
            host
        }
    } else if let Some(colon_pos) = host.rfind(':') {
        let after_colon = &host[colon_pos + 1..];
        if after_colon.chars().all(|c| c.is_ascii_digit()) {
            &host[..colon_pos]
        } else {
            host
        }
    } else {
        host
    };

    matches!(
        host_without_port,
        "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0" | "tauri.localhost" | "bifrost.local"
    )
}

/// Returns `true` if a `Host` header value refers to a recognized local host.
pub fn is_allowed_host(host_header: &str) -> bool {
    let host_lower = host_header.trim().to_ascii_lowercase();

    let host_without_port = if let Some(bracket_end) = host_lower.find(']') {
        &host_lower[..bracket_end + 1]
    } else if host_lower.matches(':').count() == 1 {
        if let Some(colon_pos) = host_lower.rfind(':') {
            let after_colon = &host_lower[colon_pos + 1..];
            if !after_colon.is_empty() && after_colon.chars().all(|c| c.is_ascii_digit()) {
                &host_lower[..colon_pos]
            } else {
                host_lower.as_str()
            }
        } else {
            host_lower.as_str()
        }
    } else {
        host_lower.as_str()
    };

    matches!(
        host_without_port,
        "localhost"
            | "127.0.0.1"
            | "[::1]"
            | "::1"
            | "0.0.0.0"
            | "tauri.localhost"
            | "bifrost.local"
    )
}

pub fn origin_matches_host(origin: &str, host: &str) -> bool {
    if host.trim().is_empty() {
        return false;
    }
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let Some(origin_host) = url.host_str() else {
        return false;
    };
    let origin_port = url.port_or_known_default();
    let host_lower = host.trim().to_ascii_lowercase();
    let origin_host_port = match origin_port {
        Some(port) => format!("{origin_host}:{port}").to_ascii_lowercase(),
        None => origin_host.to_ascii_lowercase(),
    };
    let origin_host_lower = origin_host.to_ascii_lowercase();

    host_lower == origin_host_port || host_lower == origin_host_lower
}

pub fn is_allowed_admin_origin_for_host(origin: &str, host: &str) -> bool {
    is_allowed_origin(origin) || origin_matches_host(origin, host)
}

pub fn is_valid_admin_request_parts(
    has_scheme: bool,
    path: &str,
    host_header: Option<Result<&str, ()>>,
    peer_addr: SocketAddr,
    config: &AdminSecurityConfig,
    allow_remote: bool,
) -> bool {
    let is_loopback = peer_addr.ip().is_loopback();
    if !allow_remote && !is_loopback {
        tracing::debug!(
            "Admin request rejected: peer address {} is not loopback",
            peer_addr
        );
        return false;
    }

    if has_scheme {
        tracing::debug!(
            "Admin request rejected: URI contains scheme (proxy request): {}",
            path
        );
        return false;
    }

    if !path.starts_with(ADMIN_PATH_PREFIX) {
        tracing::debug!(
            "Admin request rejected: path {} does not start with {}",
            path,
            ADMIN_PATH_PREFIX
        );
        return false;
    }

    match host_header {
        Some(Ok(host_str)) => {
            if is_loopback && !is_allowed_host(host_str) {
                tracing::debug!(
                    "Admin request rejected: loopback peer used non-local host {}",
                    host_str
                );
                return false;
            }
            if !allow_remote && !config.allowed_hosts.iter().any(|h| host_str == h) {
                tracing::debug!(
                    "Admin request rejected: host {} not in allowed list {:?}",
                    host_str,
                    config.allowed_hosts
                );
                return false;
            }
            true
        }
        Some(Err(())) => {
            tracing::debug!("Admin request rejected: invalid host header encoding");
            false
        }
        None => {
            tracing::debug!("Admin request rejected: missing host header");
            false
        }
    }
}

/// Public trust material for one live transport. Rebuild PEM from the
/// certificate DER only: the input file may contain other PEM sections.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProxyCertificate {
    pub protocol: String,
    pub address: SocketAddr,
    pub server_name: String,
    pub ca_pin: String,
    pub ca_pem: String,
}

impl ProxyCertificate {
    pub fn new(protocol: &str, address: SocketAddr, server_name: &str, der: &[u8]) -> Self {
        let encoded = STANDARD.encode(der);
        let mut ca_pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for line in encoded.as_bytes().chunks(64) {
            ca_pem.push_str(std::str::from_utf8(line).expect("Base64 is ASCII"));
            ca_pem.push('\n');
        }
        ca_pem.push_str("-----END CERTIFICATE-----\n");
        Self {
            protocol: protocol.to_owned(),
            address,
            server_name: server_name.to_owned(),
            ca_pin: format!("ca-sha256={}", hex::encode(Sha256::digest(der))),
            ca_pem,
        }
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn rule_share_error_html(error: &str) -> String {
    format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Bifrost Rule Share Error</title><style>
:root {{ color-scheme: light dark; font-family: system-ui, sans-serif; }}
main {{ max-width: 800px; margin: 40px auto; padding: 24px; }}
pre {{ white-space: pre-wrap; overflow-wrap: anywhere; padding: 16px; border: 1px solid #888; }}
</style></head><body><main><h1>Unable to apply shared Bifrost rule</h1>
<p role="alert">The share link failed validation. No shared rule was applied.</p>
<pre>{}</pre><p>Ask the sender to fix the reported error, regenerate the link with
<code>bifrost rule share</code>, and run <code>bifrost rule verify '&lt;share-url&gt;' --json</code>
before sharing it again.</p></main></body></html>"#,
        escape_html(error),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn make_req(uri: &str, host: Option<&str>) -> hyper::Request<()> {
        let mut builder = hyper::Request::builder().uri(uri);
        if let Some(h) = host {
            builder = builder.header("Host", h);
        }
        builder.body(()).unwrap()
    }

    #[test]
    fn admin_security_and_public_path_checks() {
        let cfg = AdminSecurityConfig::new(9900);
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000);
        let remote = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), 40000);

        assert!(is_cert_public_request(&make_req(
            "/_bifrost/public/cert",
            Some("127.0.0.1:9900"),
        )));
        assert!(is_cert_public_path("/_bifrost/tp"));
        assert!(!is_cert_public_path("/_bifrost/api/rules"));

        assert!(is_valid_admin_request(
            &make_req("/_bifrost/api/rules", Some("127.0.0.1:9900")),
            loopback,
            &cfg,
            false,
        ));
        assert!(!is_valid_admin_request(
            &make_req("/_bifrost/api/rules", Some("127.0.0.1:9900")),
            remote,
            &cfg,
            false,
        ));
        assert!(is_valid_admin_request(
            &make_req("/_bifrost/api/rules", Some("admin.local:9900")),
            remote,
            &cfg,
            true,
        ));
        assert!(!is_valid_admin_request(
            &make_req(
                "http://127.0.0.1:9900/_bifrost/api/rules",
                Some("127.0.0.1:9900")
            ),
            loopback,
            &cfg,
            true,
        ));
        assert!(!is_valid_admin_request(
            &make_req("/other", Some("127.0.0.1:9900")),
            loopback,
            &cfg,
            true,
        ));
        assert!(!is_valid_admin_request(
            &make_req("/_bifrost/api/rules", None),
            loopback,
            &cfg,
            true,
        ));
        assert!(!is_valid_admin_request(
            &make_req("/_bifrost/api/rules", Some("evil.com:9900")),
            loopback,
            &cfg,
            true,
        ));
        assert!(!is_valid_admin_request_parts(
            false,
            "/_bifrost/api/rules",
            Some(Err(())),
            loopback,
            &cfg,
            true,
        ));
    }

    #[test]
    fn origin_and_host_helpers_cover_loopback_and_remote_matching() {
        assert!(is_allowed_origin("http://localhost:9900"));
        assert!(is_allowed_origin("http://[::1]:9900"));
        assert!(is_allowed_origin("tauri://localhost"));
        assert!(!is_allowed_origin("https://evil.example"));
        assert!(is_allowed_host("localhost:9900"));
        assert!(is_allowed_host("[::1]:9900"));
        assert!(is_allowed_host("::1"));
        assert!(!is_allowed_host("evil.example:9900"));
        assert!(origin_matches_host("http://10.0.0.2:9900", "10.0.0.2:9900"));
        assert!(!origin_matches_host("http://10.0.0.2:9900", ""));
        assert!(!origin_matches_host("not-a-url", "10.0.0.2:9900"));
        assert!(is_allowed_admin_origin_for_host(
            "http://10.0.0.2:9900",
            "10.0.0.2:9900"
        ));
    }

    #[test]
    fn proxy_certificate_and_rule_share_error_html_format_safely() {
        let addr: SocketAddr = "127.0.0.1:8443".parse().unwrap();
        let cert = ProxyCertificate::new("https", addr, "localhost", b"demo-der-bytes");
        assert_eq!(cert.protocol, "https");
        assert_eq!(cert.address, addr);
        assert!(cert.ca_pin.starts_with("ca-sha256="));
        assert!(cert.ca_pem.starts_with("-----BEGIN CERTIFICATE-----\n"));
        assert!(cert.ca_pem.ends_with("-----END CERTIFICATE-----\n"));

        let html = rule_share_error_html("<script>alert('x') & \"y\"</script>");
        assert!(
            html.contains("&lt;script&gt;alert(&#39;x&#39;) &amp; &quot;y&quot;&lt;/script&gt;")
        );
        assert!(!html.contains("<script>alert"));
    }
}
