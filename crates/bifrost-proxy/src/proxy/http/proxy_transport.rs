use crate::proxy::encrypted::tunnels::quic_client::{
    self, QuicClientStream, QuicUpstreamProtocol, QuicUpstreamSpec, TuicUdpRelayMode,
};
use crate::proxy::encrypted::UdpFlow;
use crate::proxy::encrypted::{ss, trojan};
use crate::utils::upstream_stability::connect_tcp;
use crate::UpstreamFeedback;
use bifrost_core::{BifrostError, Result};
use bifrost_tls::{ProxyPin, TlsConfig};
use rustls::pki_types::ServerName;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::{client::TlsStream, TlsConnector};
use tokio_util::either::Either;
use url::Url;

type NonTcpTunnel = Either<ss::ClientStream, QuicClientStream>;
type Tunnel = Either<TlsStream<TcpStream>, NonTcpTunnel>;
pub(crate) type ProxyStream = Either<TcpStream, Box<Tunnel>>;

pub(crate) fn is_tunnel(rule: &str) -> bool {
    rule.starts_with("shadowsocks://")
        || rule.starts_with("trojan://")
        || rule.starts_with("hysteria2://")
        || rule.starts_with("tuic://")
}

pub(crate) fn passthrough(rule: &str) -> bool {
    rule.starts_with("https://") || is_tunnel(rule)
}

/// Returns the underlying TCP socket when the transport is backed by TCP.
/// QUIC tunnels (`hysteria2://`, `tuic://`) run over UDP and return `None`.
pub(crate) fn socket(stream: &ProxyStream) -> Option<&TcpStream> {
    match stream {
        Either::Left(tcp) => Some(tcp),
        Either::Right(stream) => match stream.as_ref() {
            Either::Left(tls) => Some(tls.get_ref().0),
            Either::Right(Either::Left(ss)) => Some(ss.get_ref()),
            Either::Right(Either::Right(_quic)) => None,
        },
    }
}

fn parse_pin(query: &str) -> Result<ProxyPin> {
    let invalid = || {
        BifrostError::Parse(
            "Expected HTTPS proxy pin-sha256 or ca-sha256 with 64 hex digits".into(),
        )
    };
    let hex = query
        .strip_prefix("pin-sha256=")
        .or_else(|| query.strip_prefix("ca-sha256="))
        .filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(invalid)?;
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(if query.starts_with("ca-sha256=") {
        ProxyPin::Ca(digest)
    } else {
        ProxyPin::Leaf(digest)
    })
}

fn profile_reader<'a>(
    url: &Url,
    profile: &'a str,
    lookup: impl Fn(&str) -> Option<String> + 'a,
) -> Result<impl Fn(&str) -> Result<String> + 'a> {
    if profile.is_empty()
        || !profile
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(BifrostError::Config(
            "Invalid proxy environment profile".into(),
        ));
    }
    let read = move |field: &str| {
        let key = format!("BIFROST_PROXY_{profile}_{field}");
        lookup(&key)
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| BifrostError::Config(format!("Missing or empty {key}")))
    };
    // A shared rule must not redirect credentials to a different host or downgrade TLS.
    let endpoint = read("ENDPOINT")?;
    let mut expected = url.clone();
    expected.set_query(None);
    if Url::parse(&endpoint).ok().as_ref() != Some(&expected) {
        return Err(BifrostError::Config(
            "Proxy environment endpoint mismatch".into(),
        ));
    }
    Ok(read)
}

fn settings(
    url: &Url,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<(Option<String>, Option<ProxyPin>)> {
    let Some(query) = url.query() else {
        return Ok((super::handler::build_upstream_proxy_auth_value(url), None));
    };
    let Some(profile) = query.strip_prefix("env=") else {
        if url.scheme() != "https" {
            return Err(BifrostError::Config(
                "pin-sha256 and ca-sha256 require HTTPS".into(),
            ));
        }
        let digest = parse_pin(query)?;
        return Ok((
            super::handler::build_upstream_proxy_auth_value(url),
            Some(digest),
        ));
    };
    let read = profile_reader(url, profile, lookup)?;
    let user = read("USERNAME")?;
    let password = read("PASSWORD")?;
    if user.contains(':') || user.contains(['\r', '\n']) || password.contains(['\r', '\n']) {
        return Err(BifrostError::Config("Invalid proxy credentials".into()));
    }
    let digest = if url.scheme() == "https" {
        Some(parse_pin(&read("PIN")?)?)
    } else {
        None
    };
    Ok((Some(super::handler::basic_auth(&user, &password)), digest))
}

fn endpoint(url: &Url) -> Result<(&str, u16)> {
    let host = url
        .host_str()
        .ok_or_else(|| BifrostError::Parse("Missing proxy host".into()))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| BifrostError::Parse("Missing proxy port".into()))?;
    Ok((host, port))
}

async fn dial(url: &Url, feedback: Option<&dyn UpstreamFeedback>) -> Result<TcpStream> {
    let (host, port) = endpoint(url)?;
    let address = host.trim_matches(['[', ']']);
    let tcp = connect_tcp((address, port)).await.map_err(|e| {
        if let Some(node) = feedback {
            // A local resource limit is not evidence against any particular node.
            if !crate::utils::upstream_stability::is_resource_pressure_error(
                Some(e.kind()),
                &e.to_string(),
            ) {
                node.failed();
            }
        }
        let authority = super::handler::proxy_authority(host, port);
        BifrostError::Network(format!(
            "Failed to connect to upstream proxy {authority}: {e}"
        ))
    })?;
    Ok(tcp)
}

async fn tls(
    url: &Url,
    digest: Option<ProxyPin>,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<TlsStream<TcpStream>> {
    let tcp = dial(url, feedback).await?;
    let address = endpoint(url)?.0.trim_matches(['[', ']']);
    crate::ensure_crypto_provider();
    let config = match digest {
        Some(hash) => TlsConfig::build_pinned_client_config(hash),
        None => super::get_tls_client_config_http1_only(false),
    };
    let name = ServerName::try_from(address.to_owned())
        .map_err(|_| BifrostError::Tls("Invalid proxy server name".into()))?;
    tokio::time::timeout(
        Duration::from_secs(10),
        TlsConnector::from(config).connect(name, tcp),
    )
    .await
    .map_err(|_| BifrostError::Tls("Proxy TLS handshake timed out".into()))
    .and_then(|result| {
        result.map_err(|e| BifrostError::Tls(format!("Proxy TLS handshake failed: {e}")))
    })
    .inspect_err(|_| {
        if let Some(node) = feedback {
            node.failed();
        }
    })
}

fn tls_stream(stream: TlsStream<TcpStream>) -> ProxyStream {
    Either::Right(Box::new(Either::Left(stream)))
}

pub(super) async fn connect(
    url: &Url,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<(ProxyStream, Option<String>)> {
    let (auth, digest) = settings(url, |key| std::env::var(key).ok())?;
    let stream = if url.scheme() == "http" {
        Either::Left(dial(url, feedback).await?)
    } else {
        tls_stream(tls(url, digest, feedback).await?)
    };
    Ok((stream, auth))
}

enum Transport {
    Shadowsocks { method: String, password: String },
    Trojan { pin: ProxyPin, password: String },
    Quic(Box<QuicUpstreamSpec>),
}

struct TunnelQuery<'a> {
    profile: &'a str,
    sni: Option<&'a str>,
    udp_relay_mode: Option<&'a str>,
}

fn parse_tunnel_query(url: &Url) -> Result<TunnelQuery<'_>> {
    let query = url
        .query()
        .ok_or_else(|| BifrostError::Config("Encrypted proxy requires ?env=PROFILE".into()))?;
    let mut profile: Option<&str> = None;
    let mut sni: Option<&str> = None;
    let mut udp_relay_mode: Option<&str> = None;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            return Err(BifrostError::Config("Invalid encrypted proxy query".into()));
        };
        if v.is_empty() {
            return Err(BifrostError::Config(
                "Empty encrypted proxy parameter".into(),
            ));
        }
        match k {
            "env" if profile.is_none() => profile = Some(v),
            "sni" if sni.is_none() => sni = Some(v),
            "udp_relay_mode" if udp_relay_mode.is_none() => udp_relay_mode = Some(v),
            _ => {
                return Err(BifrostError::Config(format!(
                    "Unknown or duplicate encrypted proxy query parameter: {k}"
                )));
            }
        }
    }
    let profile = profile
        .ok_or_else(|| BifrostError::Config("Encrypted proxy requires ?env=PROFILE".into()))?;
    Ok(TunnelQuery {
        profile,
        sni,
        udp_relay_mode,
    })
}

fn resolve_ca_pem(
    lookup: &impl Fn(&str) -> Option<String>,
    profile: &str,
) -> Result<Option<String>> {
    let pem_key = format!("BIFROST_PROXY_{profile}_CA_PEM");
    if let Some(pem) = lookup(&pem_key).filter(|v| !v.trim().is_empty()) {
        return Ok(Some(pem));
    }
    let path_key = format!("BIFROST_PROXY_{profile}_CA_CERT");
    if let Some(path) = lookup(&path_key).filter(|v| !v.trim().is_empty()) {
        let pem = std::fs::read_to_string(&path)
            .map_err(|e| BifrostError::Config(format!("Failed to read {path_key}: {e}")))?;
        return Ok(Some(pem));
    }
    Ok(None)
}

fn transport(url: &Url, lookup: impl Fn(&str) -> Option<String>) -> Result<Transport> {
    let q = parse_tunnel_query(url)?;
    let read = profile_reader(url, q.profile, &lookup)?;
    let password = read("PASSWORD")?;
    match url.scheme() {
        "shadowsocks" => {
            if q.sni.is_some() || q.udp_relay_mode.is_some() {
                return Err(BifrostError::Config(
                    "Invalid parameter for shadowsocks upstream".into(),
                ));
            }
            Ok(Transport::Shadowsocks {
                method: read("METHOD")?,
                password,
            })
        }
        "trojan" => {
            if q.udp_relay_mode.is_some() {
                return Err(BifrostError::Config(
                    "Invalid parameter for trojan upstream".into(),
                ));
            }
            Ok(Transport::Trojan {
                pin: parse_pin(&read("PIN")?)?,
                password,
            })
        }
        "hysteria2" => {
            if q.udp_relay_mode.is_some() {
                return Err(BifrostError::Config(
                    "udp_relay_mode is only valid for TUIC upstreams".into(),
                ));
            }
            let (host, port) = endpoint(url)?;
            let server_name = q
                .sni
                .map(str::to_owned)
                .or_else(|| {
                    lookup(&format!("BIFROST_PROXY_{}_SNI", q.profile))
                        .filter(|v| !v.trim().is_empty())
                })
                .unwrap_or_else(|| host.trim_matches(['[', ']']).to_owned());
            Ok(Transport::Quic(Box::new(QuicUpstreamSpec {
                protocol: QuicUpstreamProtocol::Hysteria2,
                host: host.trim_matches(['[', ']']).to_owned(),
                port,
                server_name,
                uuid: None,
                password,
                ech: None,
                ca_pem: resolve_ca_pem(&lookup, q.profile)?,
                pins: vec![],
                options: Default::default(),
                udp_relay_mode: TuicUdpRelayMode::Native,
                tuning: quic_client::current_upstream_tuning(QuicUpstreamProtocol::Hysteria2),
            })))
        }
        "tuic" => {
            let (host, port) = endpoint(url)?;
            let uuid = uuid::Uuid::parse_str(read("UUID")?.trim())
                .map_err(|_| BifrostError::Config("TUIC upstream UUID is invalid".into()))?;
            let server_name = q
                .sni
                .map(str::to_owned)
                .or_else(|| {
                    lookup(&format!("BIFROST_PROXY_{}_SNI", q.profile))
                        .filter(|v| !v.trim().is_empty())
                })
                .unwrap_or_else(|| host.trim_matches(['[', ']']).to_owned());
            let mode_str = q.udp_relay_mode.map(str::to_owned).or_else(|| {
                lookup(&format!("BIFROST_PROXY_{}_UDP_RELAY_MODE", q.profile))
                    .filter(|v| !v.trim().is_empty())
            });
            let udp_relay_mode = match mode_str.as_deref() {
                None | Some("native") => TuicUdpRelayMode::Native,
                Some("quic") => TuicUdpRelayMode::Quic,
                Some(other) => {
                    return Err(BifrostError::Config(format!(
                        "Unknown TUIC udp_relay_mode: {other}"
                    )));
                }
            };
            Ok(Transport::Quic(Box::new(QuicUpstreamSpec {
                protocol: QuicUpstreamProtocol::Tuic,
                host: host.trim_matches(['[', ']']).to_owned(),
                port,
                server_name,
                uuid: Some(uuid),
                password,
                ech: None,
                ca_pem: resolve_ca_pem(&lookup, q.profile)?,
                pins: vec![],
                options: Default::default(),
                udp_relay_mode,
                tuning: quic_client::current_upstream_tuning(QuicUpstreamProtocol::Tuic),
            })))
        }
        _ => Err(BifrostError::Config(
            "Unknown encrypted proxy protocol".into(),
        )),
    }
}

pub(super) async fn open_tunnel(
    url: &Url,
    host: &str,
    port: u16,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<ProxyStream> {
    match transport(url, |key| std::env::var(key).ok())? {
        Transport::Shadowsocks { method, password } => {
            let stream =
                ss::client(dial(url, feedback).await?, &method, &password, host, port).await?;
            Ok(Either::Right(Box::new(Either::Right(Either::Left(stream)))))
        }
        Transport::Trojan { pin, password } => {
            let mut stream = tls(url, Some(pin), feedback).await?;
            trojan::handshake(&mut stream, &password, host, port, false).await?;
            Ok(tls_stream(stream))
        }
        Transport::Quic(spec) => {
            let stream = quic_client::open_tcp(&spec, host, port, feedback).await?;
            Ok(Either::Right(Box::new(Either::Right(Either::Right(
                stream,
            )))))
        }
    }
}

fn origin_target(uri: &hyper::Uri) -> Result<(&str, u16, bool)> {
    let host = uri
        .host()
        .ok_or_else(|| BifrostError::Network("Missing origin host".into()))?;
    let https = uri.scheme() == Some(&hyper::http::uri::Scheme::HTTPS);
    Ok((
        host.trim_matches(['[', ']']),
        uri.port_u16().unwrap_or(if https { 443 } else { 80 }),
        https,
    ))
}

// A transport tunnel ends at the proxy. HTTPS still needs an independently
// verified TLS session to the origin, with ALPN matching the HTTP/1 sender.
pub(super) async fn open_http_tunnel(
    url: &Url,
    uri: &hyper::Uri,
    upstream_unsafe_ssl: bool,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<Either<ProxyStream, Box<TlsStream<ProxyStream>>>> {
    let (host, port, https) = origin_target(uri)?;
    let stream = open_tunnel(url, host, port, feedback).await?;
    if !https {
        return Ok(Either::Left(stream));
    }
    let tls = origin_tls(stream, host, upstream_unsafe_ssl).await?;
    Ok(Either::Right(Box::new(tls)))
}

// Apply the origin policy only after the proxy has authenticated.
async fn origin_tls(
    stream: ProxyStream,
    host: &str,
    upstream_unsafe_ssl: bool,
) -> Result<TlsStream<ProxyStream>> {
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| BifrostError::Tls("Invalid origin server name".into()))?;
    let connector =
        TlsConnector::from(super::get_tls_client_config_http1_only(upstream_unsafe_ssl));
    tokio::time::timeout(Duration::from_secs(10), connector.connect(name, stream))
        .await
        .map_err(|_| BifrostError::Tls("Origin TLS handshake timed out".into()))?
        .map_err(|e| BifrostError::Tls(format!("Origin TLS handshake failed: {e}")))
}

pub(crate) async fn associate(
    rule: &str,
    host: &str,
    port: u16,
    flow: UdpFlow,
    feedback: Option<&dyn UpstreamFeedback>,
) -> Result<()> {
    let url = super::handler::build_proxy_rule_url(rule)?;
    match transport(&url, |key| std::env::var(key).ok())? {
        Transport::Shadowsocks { method, password } => {
            let (server, server_port) = endpoint(&url)?;
            Ok(ss::associate(
                &format!("{server}:{server_port}"),
                &method,
                &password,
                host,
                port,
                flow,
            )
            .await?)
        }
        Transport::Trojan { pin, password } => {
            let stream = tls(&url, Some(pin), feedback).await?;
            Ok(trojan::associate(stream, &password, host, port, flow).await?)
        }
        Transport::Quic(spec) => {
            quic_client::associate_udp(&spec, host, port, flow, feedback).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::handler::connect_via_upstream_http_proxy_tunnel;
    use super::*;
    use bifrost_tls::{generate_root_ca, DynamicCertGenerator};
    use sha2::{Digest, Sha256};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use tokio_rustls::TlsAcceptor;

    #[test]
    fn tunnel_destination_uses_origin_scheme_and_explicit_port() {
        for (url, host, port, tls) in [
            ("https://origin.test/p?q=1", "origin.test", 443, true),
            ("https://origin.test:8443/", "origin.test", 8443, true),
            ("https://[::1]:80/", "::1", 80, true),
            ("http://origin.test/", "origin.test", 80, false),
            ("http://origin.test:443/", "origin.test", 443, false),
        ] {
            assert_eq!(
                origin_target(&url.parse().unwrap()).unwrap(),
                (host, port, tls)
            );
        }
    }

    #[test]
    fn environment_profiles_bind_auth_to_the_configured_origin() {
        let resolve =
            |rule: &str, endpoint: &str, user: &str, password: &str, fingerprint: &str| {
                settings(&Url::parse(rule).unwrap(), |key| {
                    Some(
                        match key {
                            "BIFROST_PROXY_SG_ENDPOINT" => endpoint,
                            "BIFROST_PROXY_SG_USERNAME" => user,
                            "BIFROST_PROXY_SG_PASSWORD" => password,
                            "BIFROST_PROXY_SG_PIN" => fingerprint,
                            _ => return None,
                        }
                        .to_owned(),
                    )
                })
            };
        let secure = "https://proxy.test:443?env=SG";
        let plain = "http://proxy.test:8080?env=SG";
        let endpoint = "https://proxy.test";
        let ca = format!("ca-sha256={}", "ab".repeat(32));
        let leaf = format!("pin-sha256={}", "cd".repeat(32));
        let (auth, pin) = resolve(secure, endpoint, "user", "p@ss:/#", &ca).unwrap();
        assert_eq!(auth.as_deref(), Some("Basic dXNlcjpwQHNzOi8j"));
        assert!(matches!(pin,Some(ProxyPin::Ca(bytes)) if bytes == [0xab;32]));
        assert!(matches!(
            resolve(secure, endpoint, "u", "p", &leaf).unwrap().1,
            Some(ProxyPin::Leaf(_))
        ));
        let (auth, pin) = resolve(plain, "http://proxy.test:8080", "user", "pass", "").unwrap();
        assert_eq!(auth.as_deref(), Some("Basic dXNlcjpwYXNz"));
        assert!(pin.is_none());
        for rule in [
            "http://proxy.test?pin-sha256=bad",
            plain,
            "https://other.test?env=SG",
            "https://proxy.test?env=",
            "https://proxy.test?env=SG&x=1",
            "https://proxy.test?env=UNKNOWN",
            "https://u:p@proxy.test?env=SG",
        ] {
            assert!(resolve(rule, endpoint, "u", "p", &ca).is_err());
        }
        for (u, p, f) in [
            ("", "p", &ca[..]),
            ("u", "", ""),
            ("u:v", "p", ""),
            ("u", "p", ""),
            ("u", "p", "invalid"),
        ] {
            assert!(resolve(secure, endpoint, u, p, f).is_err());
        }
    }

    #[derive(Debug, Default)]
    struct Failed(std::sync::atomic::AtomicBool);
    impl UpstreamFeedback for Failed {
        fn failed(&self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn connect_rejection_does_not_mark_a_reachable_proxy_down() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let node = Failed::default();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                bytes.push(socket.read_u8().await.unwrap());
            }
            socket
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                .await
                .unwrap();
        });
        let error = connect_via_upstream_http_proxy_tunnel(&url, "origin.test", 443, Some(&node))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("502"));
        assert!(!node.0.into_inner());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn refused_connection_reports_endpoint_without_credentials() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let url = Url::parse(&format!("https://user:private-password@{addr}")).unwrap();
        let node = Failed::default();
        let error = connect(&url, Some(&node)).await.unwrap_err().to_string();
        assert!(node.0.into_inner());
        assert!(error.contains(&addr.to_string()), "{error}");
        assert!(!error.contains("private-password"));
    }

    #[tokio::test]
    async fn self_signed_origin_requires_explicit_opt_in() {
        crate::ensure_crypto_provider();
        let generator = DynamicCertGenerator::new(generate_root_ca().unwrap().into());
        let key = generator.generate_for_domain("127.0.0.1").unwrap();
        let acceptor = TlsAcceptor::from(TlsConfig::build_server_config(&key).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        for allow in [false, true, false] {
            let tcp = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (peer, _) = listener.accept().await.unwrap();
            let (client, server) = tokio::join!(
                origin_tls(Either::Left(tcp), "127.0.0.1", allow),
                acceptor.accept(peer),
            );
            assert_eq!(client.is_ok(), allow);
            assert_eq!(server.is_ok(), allow);
        }
    }

    #[tokio::test]
    async fn only_a_trusted_proxy_receives_connect_and_credentials() {
        crate::ensure_crypto_provider();
        let generator = DynamicCertGenerator::new(generate_root_ca().unwrap().into());
        let key = generator.generate_for_domain("127.0.0.1").unwrap();
        let fingerprint = format!("{:x}", Sha256::digest(key.cert[0].as_ref()));
        let acceptor = TlsAcceptor::from(TlsConfig::build_server_config(&key).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("https://user:pass@{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                assert!(acceptor.accept(stream).await.is_err());
            }
            let (stream, _) = listener.accept().await.unwrap();
            let mut tls = acceptor.accept(stream).await.unwrap();
            let mut buf = vec![];
            while !buf.ends_with(b"\r\n\r\n") {
                buf.push(tls.read_u8().await.unwrap());
            }
            let headers = String::from_utf8(buf).unwrap();
            assert!(headers.starts_with("CONNECT example.com:443 HTTP/1.1\r\n"));
            assert!(headers.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"));
            tls.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            assert_eq!(tls.read_u8().await.unwrap(), 42);
        });
        for url in [
            proxy.clone(),
            format!("{proxy}?pin-sha256={}", "00".repeat(32)),
        ] {
            let node = Failed::default();
            let error =
                connect_via_upstream_http_proxy_tunnel(&url, "example.com", 443, Some(&node))
                    .await
                    .unwrap_err();
            assert!(node.0.into_inner());
            assert!(matches!(error, BifrostError::Tls(_)));
            assert!(!error.to_string().contains("user:pass"));
        }
        let mut stream = connect_via_upstream_http_proxy_tunnel(
            &format!("{proxy}?pin-sha256={fingerprint}"),
            "example.com",
            443,
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            socket(&stream)
                .unwrap()
                .peer_addr()
                .unwrap()
                .ip()
                .to_string(),
            "127.0.0.1"
        );
        stream.write_u8(42).await.unwrap();
        stream.flush().await.unwrap();
        server.await.unwrap();
    }

    #[test]
    fn transport_parses_hysteria2_and_tuic_and_rejects_invalid_params() {
        assert!(is_tunnel("hysteria2://sg.example.org:8445?env=SG_HY2"));
        assert!(is_tunnel("tuic://sg.example.org:8446?env=SG_TUIC"));
        assert!(passthrough("hysteria2://sg.example.org:8445?env=SG_HY2"));
        assert!(passthrough("tuic://sg.example.org:8446?env=SG_TUIC"));

        let hy_url =
            Url::parse("hysteria2://sg.example.org:8445?env=SG_HY2&sni=edge.example.org").unwrap();
        let hy = transport(&hy_url, |k| match k {
            "BIFROST_PROXY_SG_HY2_ENDPOINT" => Some("hysteria2://sg.example.org:8445".into()),
            "BIFROST_PROXY_SG_HY2_PASSWORD" => Some("secret".into()),
            _ => None,
        })
        .unwrap();
        let Transport::Quic(hy_spec) = hy else {
            panic!("expected Quic transport");
        };
        assert_eq!(hy_spec.protocol, QuicUpstreamProtocol::Hysteria2);
        assert_eq!(hy_spec.server_name, "edge.example.org");
        assert_eq!(hy_spec.udp_relay_mode, TuicUdpRelayMode::Native);

        let tuic_url = Url::parse(
            "tuic://sg.example.org:8446?env=SG_TUIC&sni=sg.example.org&udp_relay_mode=quic",
        )
        .unwrap();
        let tuic = transport(&tuic_url, |k| match k {
            "BIFROST_PROXY_SG_TUIC_ENDPOINT" => Some("tuic://sg.example.org:8446".into()),
            "BIFROST_PROXY_SG_TUIC_UUID" => Some("11111111-1111-4111-8111-111111111111".into()),
            "BIFROST_PROXY_SG_TUIC_PASSWORD" => Some("secret".into()),
            _ => None,
        })
        .unwrap();
        let Transport::Quic(tuic_spec) = tuic else {
            panic!("expected Quic transport");
        };
        assert_eq!(tuic_spec.protocol, QuicUpstreamProtocol::Tuic);
        assert_eq!(tuic_spec.udp_relay_mode, TuicUdpRelayMode::Quic);

        // Cover env-sourced SNI, CA_PEM, CA_CERT, default native UDP relay, and malformed query pairs
        let hy_env_url = Url::parse("hysteria2://sg.example.org:8445?env=SG_HY2").unwrap();
        let hy_env = transport(&hy_env_url, |k| match k {
            "BIFROST_PROXY_SG_HY2_ENDPOINT" => Some("hysteria2://sg.example.org:8445".into()),
            "BIFROST_PROXY_SG_HY2_PASSWORD" => Some("secret".into()),
            "BIFROST_PROXY_SG_HY2_SNI" => Some("env.example.org".into()),
            "BIFROST_PROXY_SG_HY2_CA_PEM" => Some("-----BEGIN CERTIFICATE-----\n".into()),
            _ => None,
        })
        .unwrap();
        if let Transport::Quic(spec) = hy_env {
            assert_eq!(spec.server_name, "env.example.org");
            assert!(spec.ca_pem.is_some());
        } else {
            panic!("expected Quic");
        }

        let tmp_ca = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp_ca.path(), "-----BEGIN CERTIFICATE-----\n").unwrap();
        let ca_path = tmp_ca.path().to_string_lossy().to_string();
        let tuic_env_url = Url::parse("tuic://sg.example.org:8446?env=SG_TUIC").unwrap();
        let tuic_env = transport(&tuic_env_url, |k| match k {
            "BIFROST_PROXY_SG_TUIC_ENDPOINT" => Some("tuic://sg.example.org:8446".into()),
            "BIFROST_PROXY_SG_TUIC_UUID" => Some("11111111-1111-4111-8111-111111111111".into()),
            "BIFROST_PROXY_SG_TUIC_PASSWORD" => Some("secret".into()),
            "BIFROST_PROXY_SG_TUIC_CA_CERT" => Some(ca_path.clone()),
            _ => None,
        })
        .unwrap();
        if let Transport::Quic(spec) = tuic_env {
            assert_eq!(spec.udp_relay_mode, TuicUdpRelayMode::Native);
            assert!(spec.ca_pem.is_some());
        } else {
            panic!("expected Quic");
        }

        // Negative cases: bad query, empty value, bad udp_relay_mode, HY2 with udp_relay_mode, bad CA_CERT
        for bad in [
            "hysteria2://sg.example.org:8445?barekey",
            "hysteria2://sg.example.org:8445?env=",
            "hysteria2://sg.example.org:8445?env=SG_HY2&udp_relay_mode=native",
            "hysteria2://sg.example.org:8445?env=SG_HY2&unknown=1",
            "tuic://sg.example.org:8446?env=SG_TUIC&udp_relay_mode=invalid",
            "shadowsocks://sg.example.org:8388?env=SG_SS&sni=x",
            "trojan://sg.example.org:8444?env=SG_TR&udp_relay_mode=native",
        ] {
            let u = Url::parse(bad).unwrap();
            assert!(
                transport(&u, |k| match k {
                    "BIFROST_PROXY_SG_HY2_ENDPOINT" => {
                        Some("hysteria2://sg.example.org:8445".into())
                    }
                    "BIFROST_PROXY_SG_HY2_PASSWORD" => Some("secret".into()),
                    "BIFROST_PROXY_SG_TUIC_ENDPOINT" => Some("tuic://sg.example.org:8446".into()),
                    "BIFROST_PROXY_SG_TUIC_UUID" => {
                        Some("11111111-1111-4111-8111-111111111111".into())
                    }
                    "BIFROST_PROXY_SG_TUIC_PASSWORD" => Some("secret".into()),
                    "BIFROST_PROXY_SG_SS_ENDPOINT" => {
                        Some("shadowsocks://sg.example.org:8388".into())
                    }
                    "BIFROST_PROXY_SG_SS_PASSWORD" => Some("secret".into()),
                    "BIFROST_PROXY_SG_SS_METHOD" => Some("aes-256-gcm".into()),
                    "BIFROST_PROXY_SG_TR_ENDPOINT" => Some("trojan://sg.example.org:8444".into()),
                    "BIFROST_PROXY_SG_TR_PASSWORD" => Some("secret".into()),
                    _ => None,
                })
                .is_err(),
                "expected error for {bad}"
            );
        }
    }
}
