use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::dns::DnsResolver;
use crate::ensure_crypto_provider;
use bifrost_core::{BifrostError, Result};
use bytes::{Buf, Bytes};
use h3::client::SendRequest;
use http_body_util::{combinators::UnsyncBoxBody, BodyExt, StreamBody};
use hyper::body::{Body, Frame};
use hyper::{Request, Response};
use quinn::{ClientConfig, Endpoint};
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::{DigitallySignedStruct, SignatureScheme};
use tracing::{debug, info};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_SIZE: usize = 100 * 1024 * 1024;
// Flow control limits bytes in flight, not the total size of a download.
const STREAM_RECEIVE_WINDOW_BYTES: u32 = 2 * 1024 * 1024;
const CONNECTION_RECEIVE_WINDOW_BYTES: u32 = 4 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum H3RequestError {
    #[error(transparent)]
    BeforeSend(BifrostError),
    #[error(transparent)]
    SendStarted(BifrostError),
}

impl H3RequestError {
    fn into_inner(self) -> BifrostError {
        match self {
            Self::BeforeSend(error) | Self::SendStarted(error) => error,
        }
    }
}

/// Supply Sync for Hyper's response body without queueing or prefetching.
/// Only the downstream's exclusive poll accesses the inner body.
pub struct StreamingResponseBody(Mutex<Option<UnsyncBoxBody<Bytes, BifrostError>>>);

impl Body for StreamingResponseBody {
    type Data = Bytes;
    type Error = BifrostError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>>>> {
        let inner = self.get_mut().0.get_mut().expect("body cannot be poisoned");
        let Some(body) = inner.as_mut() else {
            return Poll::Ready(None);
        };
        let result = Pin::new(body).poll_frame(cx);
        if matches!(result, Poll::Ready(None | Some(Err(_)))) {
            *inner = None;
        }
        result
    }

    fn is_end_stream(&self) -> bool {
        self.0.lock().expect("body cannot be poisoned").is_none()
    }
}

struct DriverTask(tokio::task::JoinHandle<()>);

impl Drop for DriverTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub struct Http3Client {
    endpoint: Endpoint,
}

impl Http3Client {
    pub fn new() -> Result<Self> {
        Self::new_with_options(false)
    }

    pub fn new_with_options(unsafe_ssl: bool) -> Result<Self> {
        ensure_crypto_provider();

        let mut crypto = if unsafe_ssl {
            tokio_rustls::rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(NoVerifier))
                .with_no_client_auth()
        } else {
            tokio_rustls::rustls::ClientConfig::builder()
                .with_root_certificates(crate::upstream_roots::upstream_roots())
                .with_no_client_auth()
        };

        crypto.alpn_protocols = vec![b"h3".to_vec()];

        let quic_config =
            quinn::crypto::rustls::QuicClientConfig::try_from(crypto).map_err(|e| {
                BifrostError::Tls(format!("Failed to create QUIC client config: {}", e))
            })?;

        let mut client_config = ClientConfig::new(Arc::new(quic_config));

        let mut transport_config = quinn::TransportConfig::default();
        transport_config.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));
        transport_config.keep_alive_interval(Some(Duration::from_secs(10)));
        transport_config
            .stream_receive_window(STREAM_RECEIVE_WINDOW_BYTES.into())
            .receive_window(CONNECTION_RECEIVE_WINDOW_BYTES.into());
        client_config.transport_config(Arc::new(transport_config));

        let mut endpoint = Endpoint::client("[::]:0".parse().unwrap())
            .map_err(|e| BifrostError::Network(format!("Failed to create QUIC endpoint: {}", e)))?;

        endpoint.set_default_client_config(client_config);

        info!("[HTTP/3 Client] Initialized with QUIC endpoint");
        Ok(Self { endpoint })
    }

    pub async fn request(
        &self,
        host: &str,
        port: u16,
        req: Request<Bytes>,
    ) -> Result<Response<Bytes>> {
        let addr = format!("{}:{}", host, port)
            .to_socket_addrs()
            .map_err(|e| {
                BifrostError::Network(format!("DNS resolution failed for {}: {}", host, e))
            })?
            .next()
            .ok_or_else(|| BifrostError::Network(format!("No addresses found for {}", host)))?;

        self.request_to_addr(host, addr, req).await
    }

    pub async fn request_to_addr(
        &self,
        host: &str,
        addr: SocketAddr,
        req: Request<Bytes>,
    ) -> Result<Response<Bytes>> {
        let (parts, mut body) = self
            .request_stream_to_addr(host, addr, req)
            .await
            .map_err(H3RequestError::into_inner)?
            .into_parts();
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            if let Ok(chunk) = frame?.into_data() {
                if chunk.len() > MAX_RESPONSE_SIZE.saturating_sub(bytes.len()) {
                    return Err(BifrostError::Network(
                        "HTTP/3 buffered response exceeded its byte budget".into(),
                    ));
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        Ok(Response::from_parts(parts, Bytes::from(bytes)))
    }

    pub async fn request_stream_to_addr(
        &self,
        host: &str,
        addr: SocketAddr,
        req: Request<Bytes>,
    ) -> std::result::Result<Response<StreamingResponseBody>, H3RequestError> {
        info!("[HTTP/3 Client] Connecting to {} ({}) via QUIC", host, addr);

        let connection = tokio::time::timeout(CONNECT_TIMEOUT, async {
            self.endpoint
                .connect(addr, host)
                .map_err(|e| BifrostError::Network(format!("QUIC connect error: {}", e)))?
                .await
                .map_err(|e| BifrostError::Network(format!("QUIC connection failed: {}", e)))
        })
        .await
        .map_err(|_| {
            H3RequestError::BeforeSend(BifrostError::Network(format!(
                "Connection timeout to {host}"
            )))
        })?
        .map_err(H3RequestError::BeforeSend)?;

        info!(
            "[HTTP/3 Client] QUIC connection established to {} (RTT: {:?})",
            host,
            connection.rtt()
        );

        let quinn_conn = h3_quinn::Connection::new(connection);
        let (mut driver, send_request) = h3::client::new(quinn_conn).await.map_err(|e| {
            H3RequestError::BeforeSend(BifrostError::Network(format!("H3 handshake failed: {e}")))
        })?;

        info!("[HTTP/3 Client] HTTP/3 connection ready to {}", host);

        let driver = DriverTask(tokio::spawn(async move {
            driver.wait_idle().await;
        }));
        Self::send_request(send_request, req, driver, self.endpoint.clone())
            .await
            .map_err(H3RequestError::SendStarted)
    }

    pub async fn resolve_target_addr(
        host: &str,
        port: u16,
        dns_resolver: &DnsResolver,
        dns_servers: &[String],
    ) -> Result<SocketAddr> {
        if let Some(ip) = dns_resolver.resolve(host, dns_servers).await? {
            return Ok(SocketAddr::new(ip, port));
        }

        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, port));
        }

        if dns_resolver.private_reserved() {
            return crate::dns::guarded_os_addrs(true, host, port)
                .await
                .map_err(|e| BifrostError::Network(e.to_string()))?
                .into_iter()
                .next()
                .ok_or_else(|| BifrostError::Network(format!("No addresses found for {host}")));
        }
        format!("{}:{}", host, port)
            .to_socket_addrs()
            .map_err(|e| {
                BifrostError::Network(format!("DNS resolution failed for {}: {}", host, e))
            })?
            .next()
            .ok_or_else(|| BifrostError::Network(format!("No addresses found for {}", host)))
    }

    async fn send_request(
        mut send_request: SendRequest<h3_quinn::OpenStreams, Bytes>,
        req: Request<Bytes>,
        driver: DriverTask,
        endpoint: Endpoint,
    ) -> Result<Response<StreamingResponseBody>> {
        let (parts, body) = req.into_parts();
        let mut stream = send_request
            .send_request(Request::from_parts(parts, ()))
            .await
            .map_err(|e| BifrostError::Network(format!("Failed to send H3 request: {e}")))?;
        if !body.is_empty() {
            stream
                .send_data(body)
                .await
                .map_err(|e| BifrostError::Network(format!("Failed to send H3 body: {e}")))?;
        }
        stream
            .finish()
            .await
            .map_err(|e| BifrostError::Network(format!("Failed to finish H3 request: {e}")))?;
        let response = stream
            .recv_response()
            .await
            .map_err(|e| BifrostError::Network(format!("Failed to receive H3 response: {e}")))?;
        let state = (stream, send_request, driver, endpoint, false);
        let frames = futures_util::stream::try_unfold(state, |mut state| async move {
            if state.4 {
                return Ok(None);
            }
            loop {
                match state.0.recv_data().await {
                    Ok(Some(mut data)) if data.has_remaining() => {
                        let len = data.remaining();
                        return Ok(Some((Frame::data(data.copy_to_bytes(len)), state)));
                    }
                    Ok(Some(_)) => continue,
                    Ok(None) => break,
                    Err(e) => {
                        return Err(BifrostError::Network(format!(
                            "Failed to receive H3 body: {e}"
                        )))
                    }
                }
            }
            let trailers = state.0.recv_trailers().await.map_err(|e| {
                BifrostError::Network(format!("Failed to receive H3 trailers: {e}"))
            })?;
            state.4 = true;
            Ok(trailers.map(|trailers| (Frame::trailers(trailers), state)))
        });
        Ok(response.map(|()| {
            StreamingResponseBody(Mutex::new(Some(StreamBody::new(frames).boxed_unsync())))
        }))
    }

    pub async fn check_h3_support(host: &str, port: u16) -> Result<bool> {
        let client = Self::new()?;

        let req = Request::builder()
            .method("HEAD")
            .uri(format!("https://{}:{}/", host, port))
            .header("Host", host)
            .body(Bytes::new())
            .map_err(|e| BifrostError::Parse(format!("Failed to build request: {}", e)))?;

        match client.request(host, port, req).await {
            Ok(_) => {
                info!("[HTTP/3 Client] {} supports HTTP/3", host);
                Ok(true)
            }
            Err(e) => {
                debug!("[HTTP/3 Client] {} does not support HTTP/3: {}", host, e);
                Ok(false)
            }
        }
    }
}

impl Default for Http3Client {
    fn default() -> Self {
        Self::new().expect("Failed to create HTTP/3 client")
    }
}

#[derive(Debug)]
struct NoVerifier;

impl ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, tokio_rustls::rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, tokio_rustls::rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, tokio_rustls::rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_90_no_verifier_and_client_construction() {
        use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};

        let verifier = NoVerifier;
        let cert = CertificateDer::from(vec![0u8]);
        let server_name = ServerName::try_from("localhost").unwrap();
        assert!(verifier
            .verify_server_cert(
                &cert,
                &[],
                &server_name,
                &[],
                UnixTime::since_unix_epoch(Duration::ZERO)
            )
            .is_ok());
        assert!(verifier
            .supported_verify_schemes()
            .contains(&SignatureScheme::ED25519));
        // Some CI hosts disable IPv6, in which case QUIC endpoint creation is
        // expected to fail. Both TLS configuration paths must still be safe.
        let _ = Http3Client::new();
        let _ = Http3Client::new_with_options(true);
    }

    #[tokio::test]
    async fn coverage_90_resolution_and_connection_failures_are_reported() {
        let resolver = DnsResolver::default();
        assert_eq!(
            Http3Client::resolve_target_addr("127.0.0.7", 443, &resolver, &[])
                .await
                .unwrap(),
            "127.0.0.7:443".parse().unwrap()
        );
        assert!(
            Http3Client::resolve_target_addr("invalid host name", 443, &resolver, &[])
                .await
                .is_err()
        );

        let client = Http3Client::new().unwrap();
        let request = Request::builder()
            .uri("https://invalid/")
            .body(Bytes::new())
            .unwrap();
        assert!(client
            .request("invalid host name", 443, request)
            .await
            .is_err());
        assert!(!Http3Client::check_h3_support("127.0.0.1", 9).await.unwrap());
    }

    #[tokio::test]
    async fn loopback_http3_preserves_request_body_and_response_headers() {
        ensure_crypto_provider();

        let host = "localhost";
        let ca = Arc::new(bifrost_tls::generate_root_ca().unwrap());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca.certificate_der().unwrap()).unwrap();
        let server_tls = bifrost_tls::SniResolver::new(ca)
            .resolve_server_config_with_alpn(host, &[b"h3".to_vec()])
            .unwrap();
        let server_config = quinn::crypto::rustls::QuicServerConfig::try_from(server_tls).unwrap();
        let server = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(server_config)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();

        // Trust only the ephemeral local CA for this client. No global trust changes.
        let mut client_tls = tokio_rustls::rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client_tls.alpn_protocols = vec![b"h3".to_vec()];
        let client_config = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls).unwrap();
        let mut client = Http3Client::new().unwrap();
        client
            .endpoint
            .set_default_client_config(ClientConfig::new(Arc::new(client_config)));

        let (first_read, wait_for_first_read) = tokio::sync::oneshot::channel();
        let upstream = async {
            let quic = server.accept().await.unwrap().await.unwrap();
            let mut h3 =
                h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(quic.clone()))
                    .await
                    .unwrap();
            let (request, mut stream) = h3
                .accept()
                .await
                .unwrap()
                .unwrap()
                .resolve_request()
                .await
                .unwrap();
            assert_eq!(request.method(), hyper::Method::POST);
            assert_eq!(
                request.uri().path_and_query().unwrap().as_str(),
                "/echo?q=1"
            );
            assert_eq!(request.headers()["content-type"], "text/plain");
            let mut received = Vec::new();
            while let Some(mut chunk) = stream.recv_data().await.unwrap() {
                let len = chunk.remaining();
                received.extend_from_slice(&chunk.copy_to_bytes(len));
            }
            assert_eq!(received, b"hello HTTP/3");
            stream
                .send_response(
                    Response::builder()
                        .status(201)
                        .header("x-test-upstream", "h3")
                        .body(())
                        .unwrap(),
                )
                .await
                .unwrap();
            stream
                .send_data(Bytes::from_static(b"first "))
                .await
                .unwrap();
            wait_for_first_read.await.unwrap();
            stream
                .send_data(Bytes::from_static(b"second"))
                .await
                .unwrap();
            let mut trailers = hyper::HeaderMap::new();
            trailers.append("x-test-trailer", "complete".parse().unwrap());
            trailers.append("x-test-trailer", "second-value".parse().unwrap());
            stream.send_trailers(trailers).await.unwrap();
            stream.finish().await.unwrap();
            quic.closed().await;
        };

        let request = Request::builder()
            .uri(format!("https://localhost:{}/echo?q=1", addr.port()))
            .method(hyper::Method::POST)
            .header("content-type", "text/plain")
            .body(Bytes::from_static(b"hello HTTP/3"))
            .unwrap();
        let downstream = async {
            let mut response = client
                .request_stream_to_addr(host, addr, request)
                .await
                .unwrap();
            assert_eq!(response.status(), 201);
            assert_eq!(response.headers()["x-test-upstream"], "h3");
            let mut prefix = Vec::new();
            while prefix.len() < 6 {
                let data = response
                    .body_mut()
                    .frame()
                    .await
                    .unwrap()
                    .unwrap()
                    .into_data()
                    .unwrap();
                prefix.extend_from_slice(&data);
            }
            assert_eq!(prefix, b"first ");
            first_read.send(()).unwrap();
            let rest = response.into_body().collect().await.unwrap();
            let trailers = rest.trailers().unwrap().get_all("x-test-trailer");
            assert_eq!(
                trailers.iter().collect::<Vec<_>>(),
                vec!["complete", "second-value"]
            );
            assert_eq!(rest.to_bytes(), Bytes::from_static(b"second"));
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(downstream, upstream)
        })
        .await
        .expect("HTTP/3 fixture round trip timed out");
    }

    #[tokio::test]
    #[ignore]
    async fn test_http3_client_xiaohongshu() {
        let client = Http3Client::new().unwrap();

        let req = Request::builder()
            .method("GET")
            .uri("https://edith.xiaohongshu.com/api/sns/web/global/config")
            .header("Host", "edith.xiaohongshu.com")
            .header(
                "User-Agent",
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)",
            )
            .body(Bytes::new())
            .unwrap();

        let response = client.request("edith.xiaohongshu.com", 443, req).await;
        println!("Response: {:?}", response);
        assert!(response.is_ok());
    }
}
