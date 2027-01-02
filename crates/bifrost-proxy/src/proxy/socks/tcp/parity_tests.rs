use super::*;
use crate::server::{NetworkFeatures, ResolvedRules};
use bifrost_core::Protocol;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use std::collections::HashMap;

struct StaticParityRules {
    rules: ResolvedRules,
    has_response_rules: bool,
    policy_only: bool,
}

impl RulesResolver for StaticParityRules {
    fn network_features(&self) -> NetworkFeatures {
        if self.policy_only {
            NetworkFeatures {
                process_info: Some(false),
                ..Default::default()
            }
        } else {
            NetworkFeatures::default()
        }
    }

    fn resolve_with_context(
        &self,
        _url: &str,
        _method: &str,
        _req_headers: &HashMap<String, String>,
        _req_cookies: &HashMap<String, String>,
    ) -> ResolvedRules {
        self.rules.clone()
    }

    fn has_response_rules_for_host(&self, _host: &str) -> bool {
        self.has_response_rules
    }
}

async fn connected_handler() -> (SocksHandler, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let client_fut = TcpStream::connect(addr);
    let accept_fut = listener.accept();
    let (client_res, accept_res) = tokio::join!(client_fut, accept_fut);
    let client = client_res.unwrap();
    let (server, peer_addr) = accept_res.unwrap();
    let handler = SocksHandler::new(server, peer_addr, false, None, None, 10, None);
    (handler, client)
}

fn test_tls_config() -> (Arc<TlsConfig>, rustls::ClientConfig) {
    bifrost_tls::init_crypto_provider();
    let ca = Arc::new(bifrost_tls::generate_root_ca().unwrap());
    let tls_config = Arc::new(TlsConfig {
        ca_cert: Some(vec![1]),
        ca_key: Some(vec![2]),
        cert_generator: Some(Arc::new(bifrost_tls::DynamicCertGenerator::new(
            Arc::clone(&ca),
        ))),
        sni_resolver: Some(Arc::new(bifrost_tls::SniResolver::new(Arc::clone(&ca)))),
    });
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.certificate_der().unwrap()).unwrap();
    let mut client_cfg = bifrost_tls::client_config_builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    (tls_config, client_cfg)
}

#[test]
fn parse_original_host_port_and_extract_http_host_header_cover_edge_cases() {
    assert_eq!(
        parse_original_host_port("[::1]:8443", "fallback", 80),
        ("::1", 8443)
    );
    assert_eq!(
        parse_original_host_port("[::1]", "fallback", 443),
        ("::1", 443)
    );
    assert_eq!(
        parse_original_host_port("example.test:8080", "fallback", 80),
        ("example.test", 8080)
    );
    assert_eq!(
        parse_original_host_port("example.test", "fallback", 80),
        ("example.test", 80)
    );
    assert_eq!(
        parse_original_host_port("", "fallback.test", 9090),
        ("fallback.test", 9090)
    );

    assert_eq!(
        extract_http_host_header("GET / HTTP/1.1\r\nHost: demo.test:8080\r\n\r\n").as_deref(),
        Some("demo.test")
    );
    assert_eq!(
        extract_http_host_header("GET / HTTP/1.1\r\nHost: [2001:db8::1]:8080\r\n\r\n").as_deref(),
        Some("2001:db8::1")
    );
    assert_eq!(
        extract_http_host_header("GET / HTTP/1.1\r\nHost:   \r\n\r\n"),
        None
    );
    assert_eq!(
        extract_http_host_header("GET / HTTP/1.1\r\nUser-Agent: test\r\n\r\n"),
        None
    );
}

#[test]
fn needs_full_http_handler_evaluates_all_rule_fields() {
    assert!(!needs_full_http_handler(&ResolvedRules::default()));
    assert!(!needs_full_http_handler(&ResolvedRules {
        host: Some("127.0.0.1:8080".to_string()),
        host_protocol: Some(Protocol::Host),
        ..Default::default()
    }));
    assert!(needs_full_http_handler(&ResolvedRules {
        status_code: Some(201),
        ..Default::default()
    }));
    assert!(needs_full_http_handler(&ResolvedRules {
        host_protocol: Some(Protocol::Http),
        ..Default::default()
    }));
}

#[tokio::test]
async fn can_intercept_without_upstream_and_missing_stream_errors() {
    let (mut handler, mut client) = connected_handler().await;
    assert!(!handler.can_intercept_without_upstream("a.test", 80).await);

    handler.rules = Some(Arc::new(StaticParityRules {
        rules: ResolvedRules::default(),
        has_response_rules: true,
        policy_only: false,
    }));
    assert!(handler.can_intercept_without_upstream("a.test", 443).await);

    handler.rules = Some(Arc::new(StaticParityRules {
        rules: ResolvedRules {
            proxy: Some("http://127.0.0.1:8888".to_string()),
            status_code: Some(200),
            ..Default::default()
        },
        has_response_rules: false,
        policy_only: false,
    }));
    assert!(!handler.can_intercept_without_upstream("a.test", 80).await);

    handler.rules = Some(Arc::new(StaticParityRules {
        rules: ResolvedRules {
            res_headers: vec![("X-Rule".to_string(), "1".to_string())],
            ..Default::default()
        },
        has_response_rules: false,
        policy_only: false,
    }));
    assert!(handler.can_intercept_without_upstream("a.test", 80).await);

    let err_task = tokio::spawn(async move {
        handler
            .relay_data(None, "unknown.test", 80, "socks5://unknown.test:80")
            .await
    });
    client.write_all(&[0x00, 0x01, 0x02, 0x03]).await.unwrap();
    client.shutdown().await.unwrap();
    let err = err_task.await.unwrap().unwrap_err();
    assert!(err.to_string().contains("upstream connection unavailable"));

    let (mut handler_no_rules, _client2) = connected_handler().await;
    let err = handler_no_rules
        .relay_with_http_intercept_for_host(None, "a.test", 80, "a.test", 80)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("upstream connection unavailable"));
}

#[tokio::test]
async fn socks5_http_deferred_virtual_host_serves_mock_forward_and_bad_gateway() {
    let harness = crate::runtime::test_support::TestProxyRuntime::builder()
        .port(19520)
        .build();
    let state = harness.state();

    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_port = closed_listener.local_addr().unwrap().port();
    drop(closed_listener);

    let (mut handler, mut client) = connected_handler().await;
    handler.admin_state = Some(Arc::clone(&state));
    handler.rules = Some(Arc::new(StaticParityRules {
        rules: ResolvedRules {
            status_code: Some(201),
            res_body: Some(Bytes::from_static(b"socks-mock-ok")),
            res_headers: vec![("X-Socks-Http".to_string(), "mock".to_string())],
            ..Default::default()
        },
        has_response_rules: true,
        policy_only: false,
    }));
    let server_task = tokio::spawn(async move {
        handler
            .connect_and_relay(SocksAddress::IPv4(Ipv4Addr::LOCALHOST), closed_port)
            .await
    });

    let mut reply = [0u8; 10];
    client.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], SocksReply::Succeeded as u8);
    client
        .write_all(b"GET /mock HTTP/1.1\r\nHost: virtual-mock.test\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut resp_bytes = Vec::new();
    client.read_to_end(&mut resp_bytes).await.unwrap();
    let resp_text = String::from_utf8_lossy(&resp_bytes);
    assert!(resp_text.contains("201 Created"), "resp={resp_text}");
    assert!(resp_text
        .to_ascii_lowercase()
        .contains("x-socks-http: mock"));
    assert!(resp_text.contains("socks-mock-ok"));
    server_task.await.unwrap().unwrap();

    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/fwd"))
        .and(wiremock::matchers::header("x-req-added", "socks-req"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/plain")
                .set_body_string("upstream-ok"),
        )
        .mount(&upstream)
        .await;

    let (mut fwd_handler, mut fwd_client) = connected_handler().await;
    fwd_handler.rules = Some(Arc::new(StaticParityRules {
        rules: ResolvedRules {
            host: Some(upstream.address().to_string()),
            host_protocol: Some(Protocol::Http),
            req_headers: vec![("X-Req-Added".to_string(), "socks-req".to_string())],
            res_headers: vec![("X-Res-Added".to_string(), "socks-res".to_string())],
            ..Default::default()
        },
        has_response_rules: false,
        policy_only: true,
    }));
    let fwd_task = tokio::spawn(async move {
        fwd_handler
            .connect_and_relay(SocksAddress::IPv4(Ipv4Addr::LOCALHOST), closed_port)
            .await
    });
    fwd_client.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], SocksReply::Succeeded as u8);
    fwd_client
        .write_all(b"GET /fwd HTTP/1.1\r\nHost: virtual-fwd.test\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut fwd_bytes = Vec::new();
    fwd_client.read_to_end(&mut fwd_bytes).await.unwrap();
    let fwd_text = String::from_utf8_lossy(&fwd_bytes);
    assert!(fwd_text.contains("200 OK"), "resp={fwd_text}");
    assert!(fwd_text
        .to_ascii_lowercase()
        .contains("x-res-added: socks-res"));
    assert!(fwd_text.contains("upstream-ok"));
    fwd_task.await.unwrap().unwrap();

    let (mut err_handler, mut err_client) = connected_handler().await;
    err_handler.rules = Some(Arc::new(StaticParityRules {
        rules: ResolvedRules {
            host: Some(format!("127.0.0.1:{}", closed_port)),
            host_protocol: Some(Protocol::Http),
            ..Default::default()
        },
        has_response_rules: false,
        policy_only: false,
    }));
    let err_task = tokio::spawn(async move {
        err_handler
            .connect_and_relay(SocksAddress::IPv4(Ipv4Addr::LOCALHOST), closed_port)
            .await
    });
    err_client.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], SocksReply::Succeeded as u8);
    err_client
        .write_all(b"GET /bad HTTP/1.1\r\nHost: virtual-bad.test\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut err_bytes = Vec::new();
    err_client.read_to_end(&mut err_bytes).await.unwrap();
    let err_text = String::from_utf8_lossy(&err_bytes);
    assert!(err_text.contains("502 Bad Gateway"), "resp={err_text}");
    err_task.await.unwrap().unwrap();
}

#[tokio::test]
async fn socks5_tls_intercept_negotiates_h2_and_populates_host_header() {
    let harness = crate::runtime::test_support::TestProxyRuntime::builder()
        .port(19521)
        .build();
    let state = harness.state();
    let (tls_config, client_tls_cfg) = test_tls_config();

    let upstream = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/h2-check"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/plain")
                .set_body_string("h2-upstream-ok"),
        )
        .mount(&upstream)
        .await;

    for target_port in [443u16, 8443u16] {
        let (mut handler, client) = connected_handler().await;
        handler.admin_state = Some(Arc::clone(&state));
        handler.tls_config = Some(Arc::clone(&tls_config));
        handler.tls_intercept_config = Some(TlsInterceptConfig {
            enable_tls_interception: true,
            intercept_exclude: vec![],
            intercept_include: vec![],
            app_intercept_exclude: vec![],
            app_intercept_include: vec![],
            ip_intercept_exclude: vec![],
            ip_intercept_include: vec![],
            unsafe_ssl: true,
        });
        handler.rules = Some(Arc::new(StaticParityRules {
            rules: ResolvedRules {
                host: Some(upstream.address().to_string()),
                host_protocol: Some(Protocol::Http),
                res_headers: vec![("X-Socks-H2".to_string(), "ok".to_string())],
                ..Default::default()
            },
            has_response_rules: true,
            policy_only: false,
        }));

        let server_task = tokio::spawn(async move {
            handler
                .relay_with_tls_intercept(None, "h2-socks.test", target_port, "h2-socks.test")
                .await
        });

        let connector = tokio_rustls::TlsConnector::from(Arc::new(client_tls_cfg.clone()));
        let tls_stream = connector
            .connect("h2-socks.test".try_into().unwrap(), client)
            .await
            .unwrap();
        assert_eq!(
            tls_stream.get_ref().1.alpn_protocol(),
            Some(b"h2".as_slice())
        );

        let (mut sender, h2_conn) = hyper::client::conn::http2::handshake(
            hyper_util::rt::TokioExecutor::new(),
            TokioIo::new(tls_stream),
        )
        .await
        .unwrap();
        let conn_task = tokio::spawn(async move {
            let _ = h2_conn.await;
        });
        let authority = if target_port == 443 {
            "h2-socks.test".to_string()
        } else {
            format!("h2-socks.test:{target_port}")
        };
        let req = Request::builder()
            .method(hyper::Method::GET)
            .uri(format!("https://{authority}/h2-check"))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = sender.send_request(req).await.unwrap();
        assert_eq!(resp.status(), hyper::StatusCode::OK);
        assert_eq!(resp.headers()["x-socks-h2"], "ok");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body, Bytes::from_static(b"h2-upstream-ok"));
        drop(sender);
        let _ = conn_task.await;
        let _ = server_task.await;
    }
}
