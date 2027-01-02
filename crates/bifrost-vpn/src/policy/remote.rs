//! Policy feeds only use the authenticated proxy stream. Never send the
//! virtual service name to a host resolver or follow redirects.
use super::*;
use bifrost_proxy::vpn_egress::Connection;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{body::Bytes, Request};
use hyper_util::rt::TokioIo;
use tokio_rustls::rustls::{self, pki_types::ServerName};

const FEED: &str = "http://rules.bifrost.invalid/v1/rules?";

pub(super) fn validate(s: &Value) -> io::Result<()> {
    fields(s, "type tag format url http_client update_interval rules")?;
    if let Some(v) = s.get("update_interval") {
        crate::paths::duration(v.as_str().ok_or_else(bad)?)?;
    }
    if s["type"] == "inline" {
        Set::source(&s["rules"])?;
        return Ok(());
    }
    if s["type"] != "remote" {
        return Err(bad());
    }
    let url = s["url"].as_str().ok_or_else(bad)?;
    if url.starts_with(FEED)
        && s["format"] == "source"
        && url.len() <= 2048
        && url.bytes().all(|b| b.is_ascii_graphic())
    {
        return Ok(());
    }
    if s.get("format").is_some_and(|v| v != "binary") || url.len() > 2048 || url.contains('#') {
        return Err(bad());
    }
    let uri = url.parse::<hyper::Uri>().map_err(|_| bad())?;
    let host = uri.host().ok_or_else(bad)?;
    if s.get("format").is_none() && !uri.path().ends_with(".srs") {
        return Err(bad());
    }
    if uri.scheme_str() != Some("https")
        || !matches!(
            uri.authority().unwrap().as_str().strip_prefix(host),
            Some("" | ":443")
        )
        || !profile::valid_host(host)
    {
        return Err(invalid(
            "Remote binary rules require an HTTPS URL on port 443 without credentials",
        ));
    }
    Ok(())
}
pub(crate) async fn tls_stream(
    stream: Connection,
    host: &str,
    alpn: Vec<Vec<u8>>,
    ca: Option<&str>,
) -> io::Result<tokio_rustls::client::TlsStream<Connection>> {
    let cfg = tls_config(alpn, ca)?;
    let name = ServerName::try_from(host.to_owned()).map_err(|_| bad())?;
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
        .connect(name, stream)
        .await
}
pub(super) fn tls_config(alpn: Vec<Vec<u8>>, ca: Option<&str>) -> io::Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    if let Some(pem) = ca {
        use rustls::pki_types::{pem::PemObject, CertificateDer};
        for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
            roots.add(cert.map_err(|_| bad())?).map_err(|_| bad())?;
        }
        if roots.is_empty() {
            return Err(bad());
        }
    } else {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    }
    let mut cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(io::Error::other)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    cfg.alpn_protocols = alpn;
    Ok(cfg)
}
pub(crate) async fn http(
    stream: Connection,
    host: &str,
    path: &str,
    tls: bool,
    dns: Option<Vec<u8>>,
) -> io::Result<Bytes> {
    if tls {
        return https(stream, host, path, dns, None).await;
    }
    exchange(stream, host, path, dns, false).await
}
pub(super) async fn https(
    stream: Connection,
    host: &str,
    path: &str,
    dns: Option<Vec<u8>>,
    ca: Option<&str>,
) -> io::Result<Bytes> {
    let connected =
        tls_stream(stream, host, vec![b"h2".to_vec(), b"http/1.1".to_vec()], ca).await?;
    let h2 = connected.get_ref().1.alpn_protocol() == Some(b"h2");
    exchange(Box::new(connected), host, path, dns, h2).await
}

async fn exchange(
    stream: Connection,
    host: &str,
    path: &str,
    dns: Option<Vec<u8>>,
    h2: bool,
) -> io::Result<Bytes> {
    let (req, data) = if let Some(b) = dns {
        (
            Request::post(path)
                .header("Content-Type", "application/dns-message")
                .header("Accept", "application/dns-message"),
            b,
        )
    } else {
        (Request::get(path), vec![])
    };
    let req = if h2 {
        req.uri(format!("https://{host}{path}"))
            .version(hyper::Version::HTTP_2)
    } else {
        req.header("Host", host).header("Connection", "close")
    }
    .body(Full::new(Bytes::from(data)))
    .map_err(|_| bad())?;
    let io = TokioIo::new(stream);
    if h2 {
        let (mut tx, conn) =
            hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), io)
                .await
                .map_err(io::Error::other)?;
        let request = receive(tx.send_request(req));
        tokio::pin!(request);
        tokio::select! {v=&mut request=>v,r=conn=>{r.map_err(io::Error::other)?;request.await}}
    } else {
        let (mut tx, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(io::Error::other)?;
        let request = receive(tx.send_request(req));
        tokio::pin!(request);
        tokio::select! {v=&mut request=>v,r=conn=>{r.map_err(io::Error::other)?;request.await}}
    }
}
async fn receive(
    request: impl std::future::Future<
        Output = Result<hyper::Response<hyper::body::Incoming>, hyper::Error>,
    >,
) -> io::Result<Bytes> {
    let res = request.await.map_err(io::Error::other)?;
    if !res.status().is_success() {
        return Err(invalid("Gateway policy or DNS request failed"));
    }
    Ok(Limited::new(res.into_body(), 4 * 1024 * 1024)
        .collect()
        .await
        .map_err(|_| bad())?
        .to_bytes())
}
pub(super) async fn fetch(client: &Client, set: &Value) -> io::Result<(Set, Value)> {
    validate(set)?;
    if set["type"] == "inline" {
        return Ok((Set::source(&set["rules"])?, set.clone()));
    }
    let uri = set["url"]
        .as_str()
        .unwrap()
        .parse::<hyper::Uri>()
        .map_err(|_| bad())?;
    let host = uri.host().ok_or_else(bad)?;
    let tls = uri.scheme_str() == Some("https");
    let data = tokio::time::timeout(Duration::from_secs(20), async {
        let s = client.tcp(host, if tls { 443 } else { 80 }).await?;
        http(
            s,
            host,
            uri.path_and_query().ok_or_else(bad)?.as_str(),
            tls,
            None,
        )
        .await
    })
    .await??;
    if tls {
        Ok((Set::Geo(srs::Geo::parse(&data)?), set.clone()))
    } else {
        let v: Value = serde_json::from_slice(&data)?;
        Ok((
            Set::source(&v["rules"])?,
            serde_json::json!({"tag":set["tag"],"type":"inline","rules":v["rules"]}),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, AsyncReadExt, AsyncWriteExt};
    #[tokio::test]
    async fn h2_download_uses_authority_and_exact_query() {
        use hyper_util::rt::TokioExecutor;
        for post in [false, true] {
            let (stream, peer) = duplex(4096);
            let service =
                hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| async move {
                    assert_eq!(req.uri().authority().unwrap(), "resolver.test");
                    assert_eq!(req.uri().path_and_query().unwrap(), "/policy?q=1");
                    assert_eq!(req.method(), if post { "POST" } else { "GET" });
                    assert!(!req.headers().contains_key("connection"));
                    if post {
                        assert_eq!(
                            req.into_body().collect().await.unwrap().to_bytes(),
                            &b"dns"[..]
                        );
                    }
                    Ok::<_, io::Error>(hyper::Response::new(Full::new(Bytes::from_static(b"body"))))
                });
            let builder = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
            let server = builder.serve_connection(TokioIo::new(peer), service);
            let request = exchange(
                Box::new(stream),
                "resolver.test",
                "/policy?q=1",
                post.then(|| b"dns".to_vec()),
                true,
            );
            tokio::select! {r=request=>assert_eq!(r.unwrap(),&b"body"[..]),r=server=>panic!("early server exit {r:?}")}
        }
    }
    #[tokio::test]
    async fn isolated_http_checks_the_dns_body_and_rejects_redirects() {
        let (stream, mut peer) = duplex(4096);
        let server = async {
            let mut bytes = vec![];
            while !bytes.ends_with(b"\r\n\r\n") {
                bytes.push(peer.read_u8().await.unwrap());
            }
            let headers = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
            assert!(headers.starts_with("post /dns-query http/1.1"));
            assert!(headers.contains("content-type: application/dns-message"));
            assert!(headers.contains("host: resolver.test"));
            let mut body = [0; 3];
            peer.read_exact(&mut body).await.unwrap();
            assert_eq!(body, b"dns"[..]);
            peer.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://example.org/\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        };
        let (result, _) = tokio::join!(
            http(
                Box::new(stream),
                "resolver.test",
                "/dns-query",
                false,
                Some(b"dns".to_vec())
            ),
            server
        );
        assert!(result.unwrap_err().to_string().contains("request failed"));
        let (stream, peer) = duplex(4096);
        drop(peer);
        assert!(dns::doh(
            Box::new(stream),
            "resolver.test",
            "/dns-query",
            vec![1, 2],
            None
        )
        .await
        .is_err());
    }
}
#[cfg(test)]
#[test]
fn third_party_binary_sources() {
    let binary = |url| serde_json::json!({"type":"remote","format":"binary","tag":"x","url":url});
    assert!(validate(&binary("https://example.org/a.srs?v=1")).is_ok());
    for url in [
        "http://example.org/a.srs",
        "https://u@example.org/file",
        "https://example.org/file#frag",
        "https://x..com",
        "https://example.org:70000/file",
        "file:///tmp/a",
    ] {
        assert!(validate(&binary(url)).is_err(), "{url}");
    }
}
