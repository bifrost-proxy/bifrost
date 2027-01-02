#![cfg(feature = "http3")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use bifrost_proxy::{
    Http3Client, ProxyConfig, ProxyServer, ResolvedRules, RulesResolver as ProxyRulesResolver,
};
use bifrost_tls::{generate_root_ca, init_crypto_provider, DynamicCertGenerator, TlsConfig};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;

// Both tests reserve ephemeral TCP/UDP ports before their servers bind them.
// Keep the scenarios serial so Windows cannot hand the released proxy port to
// the sibling test during that gap.
static UPSTREAM_HTTP3_E2E_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Default)]
struct StaticRulesResolver {
    enable_upstream_http3: bool,
}

impl ProxyRulesResolver for StaticRulesResolver {
    fn resolve_with_context(
        &self,
        _url: &str,
        _method: &str,
        _req_headers: &std::collections::HashMap<String, String>,
        _req_cookies: &std::collections::HashMap<String, String>,
    ) -> ResolvedRules {
        ResolvedRules {
            upstream_http3: self.enable_upstream_http3,
            ..ResolvedRules::default()
        }
    }
}

async fn pick_tcp_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

fn pick_udp_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    port
}

async fn start_h3_origin(port: u16, expected_connections: usize, ready_tx: oneshot::Sender<()>) {
    start_h3_origin_with_host(port, expected_connections, ready_tx, None, None).await;
}

struct StreamingFixture {
    first_read: Option<oneshot::Receiver<()>>,
    include_length: bool,
    close_before_headers: bool,
    close_after_first: bool,
    pause_after_first: Option<Duration>,
    sample_bytes: usize,
    lifetime: Option<OriginLifetime>,
}

struct OriginLifetime {
    sent: Arc<AtomicBool>,
    client_drained: oneshot::Receiver<()>,
}

async fn start_h3_origin_with_host(
    port: u16,
    expected_connections: usize,
    ready_tx: oneshot::Sender<()>,
    expected_host: Option<&str>,
    mut streaming_fixture: Option<StreamingFixture>,
) {
    init_crypto_provider();

    let ca = Arc::new(generate_root_ca().expect("failed to generate test CA"));
    let cert = DynamicCertGenerator::new(ca)
        .generate_for_domain("127.0.0.1")
        .expect("failed to generate test server certificate");

    let mut crypto =
        (*TlsConfig::build_server_config(&cert).expect("failed to build TLS config")).clone();
    crypto.alpn_protocols = vec![b"h3".to_vec()];
    crypto.max_early_data_size = u32::MAX;

    let quic_config = quinn::crypto::rustls::QuicServerConfig::try_from(crypto)
        .expect("failed to build QUIC server config");
    let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(quic_config));
    let transport = Arc::get_mut(&mut server_config.transport).unwrap();
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    transport.max_idle_timeout(Some(Duration::from_secs(30).try_into().unwrap()));

    let endpoint =
        quinn::Endpoint::server(server_config, format!("127.0.0.1:{port}").parse().unwrap())
            .expect("failed to bind H3 origin");

    ready_tx.send(()).unwrap();

    for _ in 0..expected_connections {
        let incoming = tokio::time::timeout(Duration::from_secs(10), endpoint.accept())
            .await
            .expect("timed out waiting for QUIC connection")
            .expect("expected one QUIC connection");
        let connection = incoming.await.expect("failed to accept QUIC connection");
        let mut h3_conn =
            h3::server::Connection::new(h3_quinn::Connection::new(connection.clone()))
                .await
                .expect("failed to create H3 server connection");

        let resolver = tokio::time::timeout(Duration::from_secs(10), h3_conn.accept())
            .await
            .expect("timed out waiting for H3 request")
            .expect("failed to accept H3 request")
            .expect("expected one H3 request");
        let (req, mut stream) = resolver
            .resolve_request()
            .await
            .expect("failed to resolve H3 request");

        assert_eq!(req.method(), hyper::Method::GET);
        assert_eq!(req.uri().path(), "/upstream-h3");
        if let Some(expected) = expected_host {
            assert_eq!(
                req.headers()
                    .get_all(hyper::header::HOST)
                    .iter()
                    .collect::<Vec<_>>(),
                vec![expected]
            );
            assert_eq!(req.uri().authority().unwrap().as_str(), expected);
        }

        if streaming_fixture
            .as_ref()
            .is_some_and(|fixture| fixture.close_before_headers)
        {
            // A routine origin shutdown after accepting a valid GET, before headers.
            connection.close(0u32.into(), b"fixture origin shutdown");
            if let Some(lifetime) = streaming_fixture
                .take()
                .and_then(|fixture| fixture.lifetime)
            {
                lifetime
                    .client_drained
                    .await
                    .expect("client did not see the shutdown");
            }
            continue;
        }
        let length = streaming_fixture
            .as_ref()
            .map_or(14, |fixture| 9 + fixture.sample_bytes);
        let mut response = hyper::Response::builder()
            .status(200)
            .header("content-type", "text/plain")
            .header("x-bifrost-upstream", "h3");
        if streaming_fixture
            .as_ref()
            .is_none_or(|fixture| fixture.include_length)
        {
            response = response.header("content-length", length.to_string());
        }
        let response = response.body(()).unwrap();

        stream
            .send_response(response)
            .await
            .expect("failed to send H3 response headers");
        let mut lifetime = None;
        if let Some(StreamingFixture {
            first_read,
            include_length: _,
            close_before_headers: _,
            close_after_first,
            pause_after_first,
            sample_bytes,
            lifetime: hold,
        }) = streaming_fixture.take()
        {
            lifetime = hold;
            stream
                .send_data(Bytes::from_static(b"first"))
                .await
                .unwrap();
            if let Some(first_read) = first_read {
                first_read
                    .await
                    .expect("downstream did not read the first bytes");
            }
            if let Some(delay) = pause_after_first {
                tokio::time::sleep(delay).await;
            }
            if close_after_first {
                connection.close(0u32.into(), b"fixture origin shutdown");
                if let Some(lifetime) = lifetime {
                    lifetime
                        .client_drained
                        .await
                        .expect("client did not see the shutdown");
                }
                continue;
            }
            if sample_bytes > 0 {
                let chunk = Bytes::from(vec![b'z'; (32 * 1024).min(sample_bytes)]);
                let mut left = sample_bytes;
                while left > 0 {
                    let n = left.min(chunk.len());
                    stream.send_data(chunk.slice(..n)).await.unwrap();
                    left -= n;
                }
            }
            stream.send_data(Bytes::from_static(b"tail")).await.unwrap();
        } else {
            stream
                .send_data(Bytes::from_static(b"upstream-h3-ok"))
                .await
                .expect("failed to send H3 response body");
        }
        stream.finish().await.expect("failed to finish H3 stream");
        if let Some(lifetime) = lifetime {
            lifetime.sent.store(true, Ordering::Release);
            // FIN queues QUIC bytes; it does not wait for them to reach the reader.
            // Keep the fixture endpoint alive through the client's successful drain.
            lifetime
                .client_drained
                .await
                .expect("downstream did not finish");
        } else {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

async fn send_proxy_request(proxy_port: u16, origin_port: u16) -> String {
    let mut stream = TcpStream::connect(format!("127.0.0.1:{proxy_port}"))
        .await
        .expect("failed to connect to proxy");
    let request = format!(
        "GET https://127.0.0.1:{origin_port}/upstream-h3 HTTP/1.1\r\n\
         Host: 127.0.0.1:{origin_port}\r\n\
         User-Agent: bifrost-upstream-h3-test\r\n\
         Connection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("failed to write proxy request");

    let mut response = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
            .await
            .expect("timed out waiting for proxy response")
            .expect("failed to read proxy response");
        if n == 0 {
            break;
        }
        response.extend_from_slice(&buf[..n]);
        if response
            .windows(b"upstream-h3-ok".len())
            .any(|w| w == b"upstream-h3-ok")
        {
            break;
        }
    }

    String::from_utf8_lossy(&response).into_owned()
}

async fn direct_h3_preflight(origin_port: u16) {
    let h3_client = Http3Client::new_with_options(true).expect("failed to create H3 client");
    let direct_req = hyper::Request::builder()
        .method("GET")
        .uri(format!("https://127.0.0.1:{origin_port}/upstream-h3"))
        .header("Host", format!("127.0.0.1:{origin_port}"))
        .body(Bytes::new())
        .unwrap();
    let direct_response = h3_client
        .request_to_addr(
            "127.0.0.1",
            format!("127.0.0.1:{origin_port}").parse().unwrap(),
            direct_req,
        )
        .await
        .expect("direct HTTP/3 preflight should succeed");
    assert_eq!(direct_response.status(), 200);
    assert_eq!(direct_response.body().as_ref(), b"upstream-h3-ok");
}

#[tokio::test]
async fn test_http_proxy_to_h3_origin_disabled_by_default() {
    let _guard = UPSTREAM_HTTP3_E2E_LOCK.lock().await;
    let test_future = async {
        init_crypto_provider();

        let origin_port = pick_udp_port();
        let proxy_port = pick_tcp_port().await;
        let (ready_tx, ready_rx) = oneshot::channel();

        let origin_handle = tokio::spawn(start_h3_origin(origin_port, 1, ready_tx));
        ready_rx.await.unwrap();

        direct_h3_preflight(origin_port).await;

        let proxy_handle = tokio::spawn(async move {
            ProxyServer::new(ProxyConfig {
                host: "127.0.0.1".to_string(),
                port: proxy_port,
                unsafe_ssl: true,
                verbose_logging: true,
                enable_socks: false,
                ..ProxyConfig::default()
            })
            .run()
            .await
            .expect("proxy server should run");
        });

        tokio::time::sleep(Duration::from_millis(150)).await;

        let response_text = send_proxy_request(proxy_port, origin_port).await;
        assert!(response_text.contains("502 Bad Gateway"), "{response_text}");

        proxy_handle.abort();
        origin_handle.await.expect("origin task should finish");
    };

    tokio::time::timeout(Duration::from_secs(20), test_future)
        .await
        .expect("upstream H3 disabled-by-default E2E timed out");
}

#[tokio::test]
async fn test_http_proxy_to_h3_origin_enabled_by_rule() {
    let _guard = UPSTREAM_HTTP3_E2E_LOCK.lock().await;
    let test_future = async {
        init_crypto_provider();

        let origin_port = pick_udp_port();
        let proxy_port = pick_tcp_port().await;
        let (ready_tx, ready_rx) = oneshot::channel();

        let origin_handle = tokio::spawn(start_h3_origin(origin_port, 2, ready_tx));
        ready_rx.await.unwrap();

        direct_h3_preflight(origin_port).await;

        let proxy_handle = tokio::spawn(async move {
            ProxyServer::new(ProxyConfig {
                host: "127.0.0.1".to_string(),
                port: proxy_port,
                unsafe_ssl: true,
                verbose_logging: true,
                enable_socks: false,
                ..ProxyConfig::default()
            })
            .with_rules(Arc::new(StaticRulesResolver {
                enable_upstream_http3: true,
            }))
            .run()
            .await
            .expect("proxy server with rule should run");
        });

        tokio::time::sleep(Duration::from_millis(150)).await;

        let response_text = send_proxy_request(proxy_port, origin_port).await;
        let response_text_lower = response_text.to_ascii_lowercase();
        assert!(response_text.contains("200 OK"), "{response_text}");
        assert!(
            response_text_lower.contains("x-bifrost-upstream: h3"),
            "{response_text}"
        );
        assert!(response_text.contains("upstream-h3-ok"), "{response_text}");

        proxy_handle.abort();
        origin_handle.await.expect("origin task should finish");
    };

    tokio::time::timeout(Duration::from_secs(20), test_future)
        .await
        .expect("upstream H3 rule-enabled E2E timed out");
}

fn request_breakpoint_rule() -> bifrost_proxy::RuleValue {
    bifrost_proxy::RuleValue {
        pattern: "127.0.0.1".into(),
        protocol: bifrost_core::Protocol::Breakpoint,
        value: "request".into(),
        options: Default::default(),
        rule_name: None,
        raw: None,
        line: None,
        auto_tls_intercept: false,
    }
}

struct BreakpointH3Rules;
impl ProxyRulesResolver for BreakpointH3Rules {
    fn resolve_with_context(
        &self,
        _url: &str,
        _method: &str,
        _headers: &std::collections::HashMap<String, String>,
        _cookies: &std::collections::HashMap<String, String>,
    ) -> ResolvedRules {
        ResolvedRules {
            upstream_http3: true,
            upstream_unsafe_ssl: true,
            rules: vec![request_breakpoint_rule()],
            ..Default::default()
        }
    }
}

#[tokio::test]
async fn breakpoint_host_edit_reaches_actual_http3_peer_once() {
    let _guard = UPSTREAM_HTTP3_E2E_LOCK.lock().await;
    tokio::time::timeout(Duration::from_secs(20), async {
        let origin_port = pick_udp_port();
        let proxy_port = pick_tcp_port().await;
        let (ready_tx, ready_rx) = oneshot::channel();
        let origin = tokio::spawn(start_h3_origin_with_host(
            origin_port,
            1,
            ready_tx,
            Some("edited-host.test"),
            None,
        ));
        ready_rx.await.unwrap();
        let state = Arc::new(bifrost_proxy::runtime::ProxyRuntime::new(proxy_port));
        state
            .breakpoint_manager
            .update_settings(bifrost_traffic::breakpoint::BreakpointSettings {
                enabled: true,
                max_body_bytes: 1024,
            });
        let proxy = ProxyServer::new(ProxyConfig {
            host: "127.0.0.1".into(),
            port: proxy_port,
            unsafe_ssl: true,
            enable_socks: false,
            ..Default::default()
        })
        .with_admin_state_shared(state.clone())
        .with_rules(Arc::new(BreakpointH3Rules));
        let proxy_task = tokio::spawn(async move {
            proxy.run().await.unwrap();
        });
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", proxy_port)).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let client = tokio::spawn(send_proxy_request(proxy_port, origin_port));
        let pause = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(pause) = state.breakpoint_manager.pending().into_iter().next() {
                    break pause;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            !client.is_finished(),
            "client must remain blocked at request breakpoint"
        );
        let mut headers = pause.headers;
        headers.retain(|(name, _)| !name.eq_ignore_ascii_case("host"));
        headers.push(("Host".into(), "edited-host.test".into()));
        assert!(state
            .breakpoint_manager
            .resume(
                &pause.request_id,
                "request",
                bifrost_traffic::breakpoint::BreakpointEdit {
                    headers: Some(headers),
                    ..Default::default()
                },
            )
            .is_ok());
        let response = client.await.unwrap();
        proxy_task.abort();
        assert!(response.contains("200 OK"), "{response}");
        assert!(response.contains("upstream-h3-ok"), "{response}");
        origin.await.unwrap();
    })
    .await
    .expect("bounded breakpoint HTTP/3 regression timed out");
}

#[tokio::test]
async fn first_chunk_streams_through_regular_http_proxy() {
    streaming_egress(false, 0, ResponseCheck::Stream).await;
}

#[tokio::test]
async fn first_chunk_streams_through_intercepted_connect() {
    streaming_egress(true, 0, ResponseCheck::Stream).await;
}

#[tokio::test]
async fn slow_regular_download_larger_than_old_limit_is_fully_streamed() {
    streaming_egress(false, 101 * 1024 * 1024, ResponseCheck::Stream).await;
}

struct ReaderPause {
    ready: oneshot::Sender<()>,
    resume: oneshot::Receiver<()>,
}

#[tokio::test]
async fn two_paused_clients_resume_complete_downloads_through_the_same_proxy() {
    let _guard = UPSTREAM_HTTP3_E2E_LOCK.lock().await;
    tokio::time::timeout(Duration::from_secs(45), async {
        init_crypto_provider();
        let proxy_port = pick_tcp_port().await;
        let proxy = ProxyServer::new(ProxyConfig {
            host: "127.0.0.1".into(),
            port: proxy_port,
            unsafe_ssl: true,
            enable_socks: false,
            ..Default::default()
        })
        .with_rules(Arc::new(StaticRulesResolver {
            enable_upstream_http3: true,
        }));
        let proxy_task = tokio::spawn(async move { proxy.run().await.unwrap() });
        let mut downloads = Vec::new();
        const SAMPLE_BYTES: usize = 32 * 1024 * 1024;
        for _ in 0..2 {
            let origin_port = pick_udp_port();
            let (ready_tx, ready_rx) = oneshot::channel();
            let (first_tx, first_rx) = oneshot::channel();
            let (paused_tx, paused_rx) = oneshot::channel();
            let (resume_tx, resume_rx) = oneshot::channel();
            let (drained_tx, drained_rx) = oneshot::channel();
            let sent = Arc::new(AtomicBool::new(false));
            let origin = tokio::spawn(start_h3_origin_with_host(
                origin_port,
                1,
                ready_tx,
                None,
                Some(StreamingFixture {
                    first_read: Some(first_rx),
                    include_length: true,
                    close_before_headers: false,
                    close_after_first: false,
                    pause_after_first: None,
                    sample_bytes: SAMPLE_BYTES,
                    lifetime: Some(OriginLifetime {
                        sent: sent.clone(),
                        client_drained: drained_rx,
                    }),
                }),
            ));
            ready_rx.await.unwrap();
            let client = tokio::spawn(async move {
                let socket = loop {
                    match TcpStream::connect(("127.0.0.1", proxy_port)).await {
                        Ok(socket) => break socket,
                        Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                    }
                };
                let authority = format!("127.0.0.1:{origin_port}");
                expect_stream(
                    socket,
                    &format!("https://{authority}/upstream-h3"),
                    &authority,
                    first_tx,
                    SAMPLE_BYTES,
                    Some(ReaderPause {
                        ready: paused_tx,
                        resume: resume_rx,
                    }),
                )
                .await;
                drained_tx.send(()).unwrap();
            });
            downloads.push((origin, client, paused_rx, resume_tx, sent));
        }
        for (_, _, paused, _, _) in &mut downloads {
            paused.await.unwrap();
        }
        // Both readers have stopped at their first chunk. Give the ordinary
        // senders time to hit flow control, before either client resumes.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(downloads
            .iter()
            .all(|(_, _, _, _, sent)| !sent.load(Ordering::Acquire)));
        let completions: Vec<_> = downloads
            .into_iter()
            .map(|(origin, client, _, resume, _)| {
                resume.send(()).unwrap();
                (origin, client)
            })
            .collect();
        for (origin, client) in completions {
            client.await.unwrap();
            origin.await.unwrap();
        }
        proxy_task.abort();
    })
    .await
    .expect("both paused clients should be able to complete their downloads");
}

#[derive(Clone, Copy)]
enum ResponseCheck {
    Stream,
    Appended,
    SlowAppended { include_length: bool },
    BudgetRejected,
    RewriteInterrupted { include_length: bool },
    OriginClosed,
    InterruptedBody,
}

impl ResponseCheck {
    fn appends(self) -> bool {
        matches!(
            self,
            Self::Appended
                | Self::SlowAppended { .. }
                | Self::BudgetRejected
                | Self::RewriteInterrupted { .. }
        )
    }

    fn pauses_request(self) -> bool {
        matches!(
            self,
            Self::RewriteInterrupted {
                include_length: true
            }
        )
    }

    fn is_stream(self) -> bool {
        matches!(self, Self::Stream)
    }
}

struct CapturedResponseRule {
    append: bool,
    pause_request: bool,
}
impl ProxyRulesResolver for CapturedResponseRule {
    fn resolve_with_context(
        &self,
        _url: &str,
        _method: &str,
        _headers: &std::collections::HashMap<String, String>,
        _cookies: &std::collections::HashMap<String, String>,
    ) -> ResolvedRules {
        ResolvedRules {
            upstream_http3: true,
            tls_intercept: Some(true), // Fixture CA; test on a non-standard loopback port.
            upstream_unsafe_ssl: true, // Private CA on this loopback test origin only.
            res_append: self.append.then(|| Bytes::from_static(b"+rule")),
            rules: self
                .pause_request
                .then(request_breakpoint_rule)
                .into_iter()
                .collect(),
            ..ResolvedRules::default()
        }
    }
}

#[tokio::test]
async fn http3_body_rule_applies_to_an_ordinary_response_without_content_length() {
    for intercepted in [false, true] {
        streaming_egress(intercepted, 0, ResponseCheck::Appended).await;
    }
}

#[tokio::test]
async fn http3_body_rule_accepts_slow_responses_with_and_without_content_length() {
    for (intercepted, include_length) in
        [(false, false), (true, true), (true, false), (false, true)]
    {
        streaming_egress(
            intercepted,
            0,
            ResponseCheck::SlowAppended { include_length },
        )
        .await;
    }
}

#[tokio::test]
async fn explicit_http3_body_rule_reports_an_over_budget_response_in_both_routes() {
    for intercepted in [false, true] {
        streaming_egress(intercepted, 0, ResponseCheck::BudgetRejected).await;
    }
}

#[tokio::test]
async fn interrupted_http3_rewrite_finishes_traffic_in_both_routes() {
    for intercepted in [false, true] {
        for include_length in [false, true] {
            streaming_egress(
                intercepted,
                0,
                ResponseCheck::RewriteInterrupted { include_length },
            )
            .await;
        }
    }
}

#[tokio::test]
async fn ordinary_http3_origin_shutdown_finishes_the_record_in_both_routes() {
    for intercepted in [false, true] {
        streaming_egress(intercepted, 0, ResponseCheck::OriginClosed).await;
    }
}

#[tokio::test]
async fn interrupted_http3_body_keeps_the_status_and_records_the_stream_failure() {
    for intercepted in [false, true] {
        streaming_egress(intercepted, 0, ResponseCheck::InterruptedBody).await;
    }
}

async fn streaming_egress(intercepted: bool, sample_bytes: usize, check: ResponseCheck) {
    let _guard = UPSTREAM_HTTP3_E2E_LOCK.lock().await;
    tokio::time::timeout(
        Duration::from_secs(if sample_bytes == 0 { 20 } else { 60 }),
        async {
            init_crypto_provider();
            let origin_port = pick_udp_port();
            let proxy_port = pick_tcp_port().await;
            let (ready_tx, ready_rx) = oneshot::channel();
            let (first_tx, first_rx) = oneshot::channel();
            let (drained_tx, drained_rx) = oneshot::channel();
            let origin = tokio::spawn(start_h3_origin_with_host(
                origin_port,
                1,
                ready_tx,
                None,
                Some(StreamingFixture {
                    first_read: (check.is_stream()
                        || matches!(check, ResponseCheck::InterruptedBody))
                    .then_some(first_rx),
                    include_length: check.is_stream()
                        || matches!(
                            check,
                            ResponseCheck::InterruptedBody
                                | ResponseCheck::SlowAppended {
                                    include_length: true
                                }
                                | ResponseCheck::RewriteInterrupted {
                                    include_length: true
                                }
                        ),
                    close_before_headers: matches!(check, ResponseCheck::OriginClosed),
                    close_after_first: matches!(
                        check,
                        ResponseCheck::InterruptedBody | ResponseCheck::RewriteInterrupted { .. }
                    ),
                    pause_after_first: match check {
                        // Give the proxy time to receive a normal response prefix before shutdown.
                        ResponseCheck::RewriteInterrupted { .. } => {
                            Some(Duration::from_millis(250))
                        }
                        // Arrive after the interactive capture deadline without exceeding the byte cap.
                        ResponseCheck::SlowAppended { .. } => Some(Duration::from_millis(2600)),
                        _ => None,
                    },
                    sample_bytes,
                    lifetime: Some(OriginLifetime {
                        sent: Arc::new(AtomicBool::new(false)),
                        client_drained: drained_rx,
                    }),
                }),
            ));
            ready_rx.await.unwrap();
            let ca = Arc::new(generate_root_ca().unwrap());
            let proxy_tls = Arc::new(bifrost_proxy::TlsConfig {
                ca_cert: Some(ca.certificate_pem().as_bytes().to_vec()),
                ca_key: Some(ca.key_pair.serialize_pem().into_bytes()),
                cert_generator: Some(Arc::new(DynamicCertGenerator::new(ca.clone()))),
                sni_resolver: None,
            });
            let rules: Arc<dyn ProxyRulesResolver> = if check.is_stream() {
                Arc::new(StaticRulesResolver {
                    enable_upstream_http3: true,
                })
            } else {
                Arc::new(CapturedResponseRule {
                    append: check.appends(),
                    pause_request: check.pauses_request(),
                })
            };
            let budget = match check {
                ResponseCheck::Stream
                | ResponseCheck::OriginClosed
                | ResponseCheck::InterruptedBody => ProxyConfig::default().max_body_buffer_size,
                ResponseCheck::Appended
                | ResponseCheck::SlowAppended { .. }
                | ResponseCheck::RewriteInterrupted { .. } => 64,
                ResponseCheck::BudgetRejected => 4,
            };
            struct TrafficCapture {
                _temp_dir: tempfile::TempDir,
                traffic_db: Arc<bifrost_traffic::TrafficDbStore>,
            }
            let capture = (!check.is_stream()).then(|| {
                let temp_dir = tempfile::TempDir::new().expect("create h3 e2e traffic temp dir");
                let traffic_db = Arc::new(
                    bifrost_traffic::TrafficDbStore::new(
                        temp_dir.path().join("traffic"),
                        1024,
                        16 * 1024 * 1024,
                        Some(24),
                    )
                    .expect("create h3 e2e TrafficDbStore"),
                );
                TrafficCapture {
                    _temp_dir: temp_dir,
                    traffic_db,
                }
            });
            let mut proxy = ProxyServer::new(ProxyConfig {
                host: "127.0.0.1".into(),
                port: proxy_port,
                unsafe_ssl: true,
                intercept_include: intercepted
                    .then(|| "127.0.0.1".to_owned())
                    .into_iter()
                    .collect(),
                enable_socks: false,
                max_body_buffer_size: budget,
                ..Default::default()
            })
            .with_tls_config(proxy_tls)
            .with_rules(rules);
            let resume_request = if let Some(capture) = &capture {
                let state = Arc::new(
                    bifrost_proxy::runtime::ProxyRuntime::new(proxy_port)
                        .with_traffic_db_store_shared(capture.traffic_db.clone())
                        .with_max_body_buffer_size(budget),
                );
                proxy = proxy.with_admin_state_shared(state.clone());
                check.pauses_request().then(|| {
                    tokio::spawn(resume_pending_request(state, capture.traffic_db.clone()))
                })
            } else {
                None
            };
            let proxy_task = tokio::spawn(async move {
                proxy.run().await.unwrap();
            });
            let mut sok = loop {
                match TcpStream::connect(("127.0.0.1", proxy_port)).await {
                    Ok(sok) => break sok,
                    Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            };
            let authority = format!("127.0.0.1:{origin_port}");
            if intercepted {
                sok.write_all(
                    format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
                let mut response = Vec::new();
                while !response.ends_with(b"\r\n\r\n") {
                    assert!(response.len() < 4096);
                    response.push(sok.read_u8().await.unwrap());
                }
                let response = String::from_utf8(response).unwrap();
                assert!(response.starts_with("HTTP/1.1 200"), "{response}");
                let mut roots = tokio_rustls::rustls::RootCertStore::empty();
                roots.add(ca.certificate_der().unwrap()).unwrap();
                let config = bifrost_tls::client_config_builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
                    .connect("127.0.0.1".try_into().unwrap(), sok)
                    .await
                    .unwrap();
                expect_response(
                    tls,
                    "/upstream-h3",
                    &authority,
                    first_tx,
                    sample_bytes,
                    check,
                )
                .await;
            } else {
                expect_response(
                    sok,
                    &format!("https://{authority}/upstream-h3"),
                    &authority,
                    first_tx,
                    sample_bytes,
                    check,
                )
                .await;
            }
            drained_tx.send(()).unwrap();
            origin.await.unwrap();
            let pending_id = if let Some(resume_request) = resume_request {
                Some(resume_request.await.unwrap())
            } else {
                None
            };
            if let Some(capture) = &capture {
                let expected_url = format!("https://{authority}/upstream-h3");
                let record = tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        let recent = capture.traffic_db.query_latest_window(16);
                        if let Some(record) = recent
                            .records
                            .iter()
                            .filter_map(|summary| capture.traffic_db.get_by_id(&summary.id))
                            .find(|record| {
                                record.url == expected_url
                                    && pending_id.as_ref().is_none_or(|id| &record.id == id)
                                    && record.status != 0
                                    && (!matches!(check, ResponseCheck::InterruptedBody)
                                        || record.error_message.is_some())
                            })
                        {
                            break record;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap_or_else(|elapsed| {
                    let observed: Vec<_> = capture
                        .traffic_db
                        .query_latest_window(16)
                        .records
                        .iter()
                        .filter_map(|summary| capture.traffic_db.get_by_id(&summary.id))
                        .map(|r| {
                            (
                                r.id,
                                r.url,
                                r.status,
                                r.download_bytes,
                                r.error_message,
                                r.client_pid,
                            )
                        })
                        .collect();
                    panic!(
                        "traffic must have a completed record (intercepted={intercepted}): {elapsed:?}; observed={observed:?}"
                    );
                });
                match check {
                    ResponseCheck::Appended | ResponseCheck::SlowAppended { .. } => {
                        assert_eq!(record.status, 200);
                        assert!(record.error_message.is_none());
                    }
                    ResponseCheck::BudgetRejected => {
                        assert_eq!(record.status, 502);
                        assert!(record
                            .error_message
                            .as_deref()
                            .is_some_and(|reason| reason.contains("buffer budget")));
                    }
                    ResponseCheck::OriginClosed => {
                        assert_eq!(record.status, 502);
                        assert!(record.error_message.as_deref().is_some_and(|reason| reason
                            .contains("H3")
                            || reason.contains("HTTP/3")));
                    }
                    ResponseCheck::RewriteInterrupted { .. } => {
                        assert_eq!(record.status, 502);
                        assert_eq!(
                            record.error_message.as_deref(),
                            Some("Upstream HTTP/3 response ended before completion")
                        );
                    }
                    ResponseCheck::InterruptedBody => {
                        assert_eq!(record.status, 200);
                        assert_eq!(record.download_bytes, 5);
                        assert_eq!(
                            record.error_message.as_deref(),
                            Some("Upstream HTTP/3 response ended before completion")
                        );
                    }
                    ResponseCheck::Stream => unreachable!(),
                }
            }
            proxy_task.abort();
        },
    )
    .await
    .expect("origin must wait for actual downstream delivery of the first chunk");
}

async fn resume_pending_request(
    state: Arc<bifrost_proxy::runtime::ProxyRuntime>,
    traffic: Arc<bifrost_traffic::traffic_db::TrafficDbStore>,
) -> String {
    state
        .breakpoint_manager
        .update_settings(bifrost_traffic::breakpoint::BreakpointSettings {
            enabled: true,
            max_body_bytes: 64,
        });
    let pending = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(pending) = state.breakpoint_manager.pending().into_iter().next() {
                if let Some(record) = traffic.get_by_id(&pending.request_id) {
                    assert_eq!(record.status, 0);
                    break pending;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the normal request breakpoint should create a pending traffic record");
    assert!(state
        .breakpoint_manager
        .resume(&pending.request_id, "request", Default::default())
        .is_ok());

    pending.request_id
}

async fn expect_response<T>(
    io: T,
    uri: &str,
    authority: &str,
    first_tx: oneshot::Sender<()>,
    sample_bytes: usize,
    check: ResponseCheck,
) where
    T: AsyncReadExt + AsyncWriteExt + Unpin + Send + 'static,
{
    if check.is_stream() {
        expect_stream(io, uri, authority, first_tx, sample_bytes, None).await;
        return;
    }
    let (response, driver) = request_proxy_response(io, uri, authority).await;
    let status = response.status();
    if matches!(check, ResponseCheck::RewriteInterrupted { .. }) {
        assert_eq!(
            response.headers()["x-bifrost-error"],
            "HTTP3_RESPONSE_BODY_READ_FAILED"
        );
    }
    if matches!(check, ResponseCheck::InterruptedBody) {
        assert_eq!(status, 200);
        let mut body = response.into_body();
        let mut first = Vec::new();
        while first.len() < 5 {
            first.extend_from_slice(&body.frame().await.unwrap().unwrap().into_data().unwrap());
        }
        assert_eq!(first, b"first");
        first_tx.send(()).unwrap();
        assert!(body
            .frame()
            .await
            .expect("expected truncated response error")
            .is_err());
        driver.abort();
        return;
    }
    let body = response.into_body().collect().await.unwrap().to_bytes();
    match check {
        ResponseCheck::Appended | ResponseCheck::SlowAppended { .. } => {
            assert_eq!(status, 200);
            assert_eq!(body.as_ref(), b"firsttail+rule");
        }
        ResponseCheck::BudgetRejected
        | ResponseCheck::OriginClosed
        | ResponseCheck::RewriteInterrupted { .. } => {
            assert_eq!(status, 502, "{}", String::from_utf8_lossy(&body));
        }
        ResponseCheck::Stream | ResponseCheck::InterruptedBody => unreachable!(),
    }
    driver.abort();
}

async fn request_proxy_response<T>(
    io: T,
    uri: &str,
    authority: &str,
) -> (
    hyper::Response<hyper::body::Incoming>,
    tokio::task::JoinHandle<Result<(), hyper::Error>>,
)
where
    T: AsyncReadExt + AsyncWriteExt + Unpin + Send + 'static,
{
    let (mut sender, connection) =
        hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(TokioIo::new(io))
            .await
            .unwrap();
    let driver = tokio::spawn(connection);
    let response = sender
        .send_request(
            hyper::Request::builder()
                .uri(uri)
                .header("host", authority)
                .body(Empty::new())
                .unwrap(),
        )
        .await
        .unwrap();
    (response, driver)
}

async fn expect_stream<T>(
    io: T,
    uri: &str,
    authority: &str,
    first_tx: oneshot::Sender<()>,
    sample_bytes: usize,
    reader_pause: Option<ReaderPause>,
) where
    T: AsyncReadExt + AsyncWriteExt + Unpin + Send + 'static,
{
    let (response, driver) = request_proxy_response(io, uri, authority).await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-bifrost-upstream"], "h3");
    let mut body = response.into_body();
    let mut first = Vec::new();
    while first.len() < 5 {
        first.extend_from_slice(&body.frame().await.unwrap().unwrap().into_data().unwrap());
    }
    assert_eq!(first, b"first");
    first_tx.send(()).unwrap();
    if let Some(pause) = reader_pause {
        pause.ready.send(()).unwrap();
        pause.resume.await.unwrap();
    } else if sample_bytes > 0 {
        // A normal downstream can pause reading while the origin is still sending.
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let mut sample_left = sample_bytes;
    let mut tail = Vec::with_capacity(4);
    while let Some(frame) = body.frame().await {
        let chunk = frame.unwrap().into_data().unwrap();
        let sample_len = sample_left.min(chunk.len());
        assert!(chunk[..sample_len].iter().all(|byte| *byte == b'z'));
        sample_left -= sample_len;
        assert!(chunk.len() - sample_len <= 4 - tail.len());
        tail.extend_from_slice(&chunk[sample_len..]);
    }
    assert_eq!(
        sample_left, 0,
        "stream ended before the whole sample arrived"
    );
    assert_eq!(tail, b"tail");
    driver.abort();
}
