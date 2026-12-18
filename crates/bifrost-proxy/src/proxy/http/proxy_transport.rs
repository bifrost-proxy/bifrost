use crate::utils::upstream_stability::connect_tcp;
use bifrost_core::{BifrostError, Result};
use bifrost_tls::{ProxyPin, TlsConfig};
use rustls::pki_types::ServerName;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_rustls::{client::TlsStream, TlsConnector};
use tokio_util::either::Either;
use url::Url;

pub(crate) type ProxyStream = Either<TcpStream, Box<TlsStream<TcpStream>>>;

pub(crate) fn socket(stream: &ProxyStream) -> &TcpStream {
    match stream {
        Either::Left(tcp) => tcp,
        Either::Right(tls) => tls.get_ref().0,
    }
}

fn pin(url: &Url) -> Result<Option<ProxyPin>> {
    let Some(query) = url.query() else {
        return Ok(None);
    };
    let invalid = || {
        BifrostError::Parse(
            "Expected HTTPS proxy pin-sha256 or ca-sha256 with 64 hex digits".into(),
        )
    };
    let hex = query
        .strip_prefix("pin-sha256=")
        .or_else(|| query.strip_prefix("ca-sha256="))
        .filter(|s| {
            url.scheme() == "https" && s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())
        })
        .ok_or_else(invalid)?;
    let mut digest = [0; 32];
    for (i, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| invalid())?;
    }
    Ok(Some(if query.starts_with("ca-sha256=") {
        ProxyPin::Ca(digest)
    } else {
        ProxyPin::Leaf(digest)
    }))
}

pub(super) async fn connect(url: &Url) -> Result<ProxyStream> {
    let host = url
        .host_str()
        .ok_or_else(|| BifrostError::Parse("Missing proxy host".into()))?
        .trim_matches(['[', ']']);
    let port = url
        .port_or_known_default()
        .ok_or_else(|| BifrostError::Parse("Missing proxy port".into()))?;
    let digest = pin(url)?;
    let tcp = connect_tcp((host, port)).await.map_err(|e| {
        BifrostError::Network(format!(
            "Failed to connect to upstream proxy {}: {}",
            super::handler::proxy_authority(host, port),
            e
        ))
    })?;
    if url.scheme() == "http" {
        return Ok(Either::Left(tcp));
    }
    crate::ensure_crypto_provider();
    let config = match digest {
        Some(hash) => TlsConfig::build_pinned_client_config(hash),
        None => super::get_tls_client_config_http1_only(false),
    };
    let name = ServerName::try_from(host.to_owned())
        .map_err(|_| BifrostError::Tls("Invalid proxy server name".into()))?;
    let tls = tokio::time::timeout(
        Duration::from_secs(10),
        TlsConnector::from(config).connect(name, tcp),
    )
    .await
    .map_err(|_| BifrostError::Tls("Proxy TLS handshake timed out".into()))?
    .map_err(|e| BifrostError::Tls(format!("Proxy TLS handshake failed: {e}")))?;
    Ok(Either::Right(Box::new(tls)))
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
            let error = connect_via_upstream_http_proxy_tunnel(&url, "example.com", 443)
                .await
                .unwrap_err();
            assert!(matches!(error, BifrostError::Tls(_)));
            assert!(!error.to_string().contains("user:pass"));
        }
        let mut stream = connect_via_upstream_http_proxy_tunnel(
            &format!("{proxy}?pin-sha256={fingerprint}"),
            "example.com",
            443,
        )
        .await
        .unwrap();
        assert_eq!(
            socket(&stream).peer_addr().unwrap().ip().to_string(),
            "127.0.0.1"
        );
        stream.write_u8(42).await.unwrap();
        stream.flush().await.unwrap();
        server.await.unwrap();
    }
}
