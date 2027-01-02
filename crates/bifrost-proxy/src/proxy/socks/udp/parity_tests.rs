use super::*;
use crate::server::{NetworkFeatures, ResolvedRules, TlsConfig};
use bytes::{Buf, Bytes};
use std::net::{Ipv4Addr, Ipv6Addr};

struct H3TestRules {
    sniff: Option<bool>,
    rules: ResolvedRules,
}

impl RulesResolver for H3TestRules {
    fn network_features(&self) -> NetworkFeatures {
        NetworkFeatures {
            sniff: self.sniff,
            ..Default::default()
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
        true
    }
}

fn make_test_inspector(
    state: Arc<AdminState>,
    port: u16,
) -> (Arc<Inspector>, rustls::ClientConfig) {
    bifrost_tls::init_crypto_provider();
    let ca = Arc::new(bifrost_tls::generate_root_ca().unwrap());
    let tls = Arc::new(TlsConfig {
        ca_cert: Some(vec![1]),
        ca_key: Some(vec![2]),
        cert_generator: Some(Arc::new(bifrost_tls::DynamicCertGenerator::new(
            Arc::clone(&ca),
        ))),
        sni_resolver: Some(Arc::new(bifrost_tls::SniResolver::new(Arc::clone(&ca)))),
    });
    let inspector = Arc::new(Inspector {
        dns: Arc::new(DnsResolver::new(false)),
        port,
        state,
        tls,
        push: None,
        verbose: true,
    });
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.certificate_der().unwrap()).unwrap();
    let mut client_tls = bifrost_tls::client_config_builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client_tls.alpn_protocols = vec![b"h3".to_vec()];
    (inspector, client_tls)
}

#[tokio::test]
async fn socks_h3_router_guards_address_variants_and_prune() {
    let harness = crate::runtime::test_support::TestProxyRuntime::builder()
        .port(19530)
        .build();
    let state = harness.state();
    let (inspector, _) = make_test_inspector(Arc::clone(&state), 19530);
    let relay_socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let src: SocketAddr = "127.0.0.1:45000".parse().unwrap();
    let mut router = SocksH3Router::default();

    assert!(!router
        .try_intercept(
            &relay_socket,
            src,
            (&SocksAddress::IPv4(Ipv4Addr::LOCALHOST), 443),
            &[0xc0; 1200],
            &None,
            &Some(Arc::clone(&inspector)),
        )
        .await
        .unwrap());

    let sniff_off: Option<Arc<dyn RulesResolver>> = Some(Arc::new(H3TestRules {
        sniff: Some(false),
        rules: ResolvedRules::default(),
    }));
    assert!(!router
        .try_intercept(
            &relay_socket,
            src,
            (&SocksAddress::IPv4(Ipv4Addr::LOCALHOST), 443),
            &[0xc0; 1200],
            &sniff_off,
            &Some(Arc::clone(&inspector)),
        )
        .await
        .unwrap());

    let sniff_on: Option<Arc<dyn RulesResolver>> = Some(Arc::new(H3TestRules {
        sniff: Some(true),
        rules: ResolvedRules::default(),
    }));
    assert!(!router
        .try_intercept(
            &relay_socket,
            src,
            (&SocksAddress::IPv6(Ipv6Addr::LOCALHOST), 443),
            &[0x40; 32],
            &sniff_on,
            &Some(Arc::clone(&inspector)),
        )
        .await
        .unwrap());

    for addr in [
        SocksAddress::IPv4(Ipv4Addr::new(198, 51, 100, 1)),
        SocksAddress::IPv6(Ipv6Addr::LOCALHOST),
        SocksAddress::DomainName("h3-disabled.test".to_string()),
    ] {
        assert!(!router
            .try_intercept(
                &relay_socket,
                src,
                (&addr, 443),
                &[0xc0; 1200],
                &sniff_on,
                &Some(Arc::clone(&inspector)),
            )
            .await
            .unwrap());
    }

    let (tx, _rx) = mpsc::channel(1);
    router.forwarders.spawn(async {});
    tokio::task::yield_now().await;
    router.clients.insert(
        src,
        SocksClientH3 {
            names: sniff::QuicHints::default(),
            h3: h3_in::Sessions::default(),
            replies_tx: tx,
            last_active: Instant::now() - SESSION_TIMEOUT - Duration::from_secs(1),
        },
    );
    router.prune();
    assert!(router.clients.is_empty());

    {
        let mut cfg = state.runtime_config.write().await;
        cfg.enable_tls_interception = true;
    }
    for port in 1..=(MAX_H3_CLIENTS as u16) {
        let (tx, _rx) = mpsc::channel(1);
        router.clients.insert(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 20000 + port)),
            SocksClientH3 {
                names: sniff::QuicHints::default(),
                h3: h3_in::Sessions::default(),
                replies_tx: tx,
                last_active: Instant::now(),
            },
        );
    }
    assert!(!router
        .try_intercept(
            &relay_socket,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 59999)),
            (&SocksAddress::DomainName("overflow.test".to_string()), 443),
            &[0xc0; 1200],
            &sniff_on,
            &Some(Arc::clone(&inspector)),
        )
        .await
        .unwrap());
}

#[tokio::test]
async fn socks5_udp_relay_intercepts_native_http3_and_applies_mock_rules() {
    let harness = crate::runtime::test_support::TestProxyRuntime::builder()
        .port(19531)
        .build();
    let state = harness.state();
    {
        let mut cfg = state.runtime_config.write().await;
        cfg.enable_tls_interception = true;
    }
    let (inspector, client_tls) = make_test_inspector(Arc::clone(&state), 19531);
    let rules: Arc<dyn RulesResolver> = Arc::new(H3TestRules {
        sniff: Some(true),
        rules: ResolvedRules {
            status_code: Some(201),
            res_body: Some(Bytes::from_static(b"socks5-h3-unit-ok")),
            res_headers: vec![("X-Socks5-H3".to_string(), "yes".to_string())],
            ..Default::default()
        },
    });

    let mut relay = UdpRelay::new("127.0.0.1:0".parse().unwrap())
        .with_rules(rules)
        .with_admin_state(Some(Arc::clone(&state)))
        .with_inspector(Some(inspector));
    let relay_addr = relay.start().await.unwrap();

    let client_facing = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let relay_facing = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let bridge_addr = client_facing.local_addr().unwrap();
    let quic_client_peer: Arc<RwLock<Option<SocketAddr>>> = Arc::new(RwLock::new(None));

    let up_client = Arc::clone(&client_facing);
    let up_relay = Arc::clone(&relay_facing);
    let up_peer = Arc::clone(&quic_client_peer);
    let up_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((len, from)) = up_client.recv_from(&mut buf).await {
            *up_peer.write().await = Some(from);
            let mut wrapped = Vec::with_capacity(10 + len);
            wrapped.extend_from_slice(&[0, 0, 0, 1, 198, 51, 100, 10, 0x01, 0xbb]);
            wrapped.extend_from_slice(&buf[..len]);
            let _ = up_relay.send_to(&wrapped, relay_addr).await;
        }
    });

    let down_client = Arc::clone(&client_facing);
    let down_relay = Arc::clone(&relay_facing);
    let down_peer = Arc::clone(&quic_client_peer);
    let down_task = tokio::spawn(async move {
        let mut buf = [0u8; 4096];
        while let Ok((len, _)) = down_relay.recv_from(&mut buf).await {
            if len > 10 {
                if let Some(peer) = *down_peer.read().await {
                    let _ = down_client.send_to(&buf[10..len], peer).await;
                }
            }
        }
    });

    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let quic_cfg = quinn::crypto::rustls::QuicClientConfig::try_from(client_tls).unwrap();
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quic_cfg)));
    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect(bridge_addr, "h3-socks-unit.test").unwrap(),
    )
    .await
    .expect("QUIC handshake timed out")
    .expect("QUIC handshake failed");

    let (mut driver, mut send_req) = h3::client::new(h3_quinn::Connection::new(conn))
        .await
        .unwrap();
    let driver_task = tokio::spawn(async move {
        let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
    });

    let req = hyper::Request::builder()
        .method(hyper::Method::GET)
        .uri("https://h3-socks-unit.test/h3-mock")
        .body(())
        .unwrap();
    let mut stream = send_req.send_request(req).await.unwrap();
    stream.finish().await.unwrap();
    let resp = stream.recv_response().await.unwrap();
    assert_eq!(resp.status(), hyper::StatusCode::CREATED);
    assert_eq!(resp.headers()["x-socks5-h3"], "yes");

    let mut body = Vec::new();
    while let Some(chunk) = stream.recv_data().await.unwrap() {
        body.extend_from_slice(chunk.chunk());
    }
    assert_eq!(String::from_utf8_lossy(&body), "socks5-h3-unit-ok");

    drop(send_req);
    driver_task.abort();
    up_task.abort();
    down_task.abort();
    relay.shutdown().await;
}
