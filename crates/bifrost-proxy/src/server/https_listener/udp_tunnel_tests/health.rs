use super::*;
use bifrost_vpn_control::health::{Layer, Probe, Reason, Report};
use bytes::Buf;

async fn check_ready(state: &crate::runtime::ProxyRuntime, protocol: &str) -> Report {
    timeout(Duration::from_secs(10), async {
        loop {
            match state.vpn_listeners.diagnose(protocol).await {
                Ok((_, report)) => return report,
                Err(hyper::StatusCode::CONFLICT) => tokio::task::yield_now().await,
                Err(status) => panic!("{status}"),
            }
        }
    })
    .await
    .unwrap()
}

async fn request(
    client: &mut h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
    req: hyper::http::request::Builder,
) -> (hyper::Response<()>, Vec<u8>) {
    let mut stream = client.send_request(req.body(()).unwrap()).await.unwrap();
    stream.finish().await.unwrap();
    let headers = stream.recv_response().await.unwrap();
    let mut body = vec![];
    while let Some(mut chunk) = stream.recv_data().await.unwrap() {
        body.extend(chunk.copy_to_bytes(chunk.remaining()));
    }
    (headers, body)
}

#[tokio::test]
async fn quic_health_site_never_upgrades_an_existing_visitor() {
    timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = [
            ("BIFROST_HYSTERIA2_LISTEN", "127.0.0.1:0"),
            ("BIFROST_HYSTERIA2_NAME", "localhost"),
            ("BIFROST_HYSTERIA2_USERS", r#"{"check":"private"}"#),
            ("BIFROST_HYSTERIA2_WEB_HTML", " "),
        ];
        assert!(configured(dir.path(), &settings).await.is_err());
        settings[3].1 = "<p>hello</p>";
        let listeners = configured(dir.path(), &settings).await.unwrap();
        let (ep, addr) = endpoint(&listeners.quic[0]);
        let server = ProxyServer::new(ProxyConfig::default());
        let task = tokio::spawn(async move { listeners.serve(&server).await });
        let c = ep.connect(addr, "localhost").unwrap().await.unwrap();
        let (_driver, mut client) = h3::client::new(h3_quinn::Connection::new(c.clone()))
            .await
            .unwrap();
        let url = format!("https://localhost:{}/", addr.port());
        let (headers, body) = request(&mut client, hyper::Request::get(&url)).await;
        assert_eq!(headers.status(), 200);
        assert_eq!(body, b"<p>hello</p>");
        assert_eq!(
            headers.headers()["content-type"],
            "text/html; charset=utf-8"
        );
        let (head, empty) = request(&mut client, hyper::Request::head(&url)).await;
        assert_eq!(headers.headers()["content-length"], "12");
        assert_eq!(head.status(), 200);
        assert_eq!(
            head.headers()["content-type"],
            headers.headers()["content-type"]
        );
        assert!(!head.headers().contains_key("content-length"));
        assert!(empty.is_empty());
        for invalid in [
            hyper::Request::get(format!("{url}_bifrost/api/config")),
            hyper::Request::get(&url).header("hysteria-auth", "private"),
            hyper::Request::post("https://hysteria/auth").header("hysteria-auth", "private"),
        ] {
            let (status, data) = request(&mut client, invalid).await;
            assert_eq!(status.status(), 404);
            assert!(data.is_empty());
            assert!(!status.headers().contains_key("hysteria-udp"));
        }
        // HTTP/3 is still active; no proxy stream or datagram reader was installed.
        assert_eq!(
            request(&mut client, hyper::Request::get(&url)).await.1,
            body
        );
        let origin = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dst = origin.local_addr().unwrap().to_string();
        let mut packet = vec![0, 0, 0, 1, 0, 0, 0, 1, dst.len() as u8];
        packet.extend(dst.as_bytes());
        packet.extend(b"private");
        c.send_datagram(packet.into()).unwrap();
        assert!(timeout(Duration::from_millis(150), origin.readable())
            .await
            .is_err());
        c.close(0u32.into(), b"");
        task.abort();
        let _ = task.await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn quic_health_proves_replies_only_with_trusted_identity_and_named_account() {
    timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir().unwrap();
        let users = format!(r#"{{"{ID}":"{PASSWORD}"}}"#);
        let listeners = configured(
            dir.path(),
            &[
                ("BIFROST_TUIC_LISTEN", "127.0.0.1:0"),
                ("BIFROST_TUIC_NAME", "localhost"),
                ("BIFROST_TUIC_USERS", &users),
                ("BIFROST_TUIC_PROBE_USER", ID),
                ("BIFROST_HYSTERIA2_LISTEN", "127.0.0.1:0"),
                ("BIFROST_HYSTERIA2_NAME", "localhost"),
                ("BIFROST_HYSTERIA2_USERS", r#"{"tester":"local-check"}"#),
                ("BIFROST_HYSTERIA2_PROBE_USER", "tester"),
                ("BIFROST_HYSTERIA2_WEB_HTML", "<p>public</p>"),
            ],
        )
        .await
        .unwrap();
        let state = Arc::new(crate::runtime::ProxyRuntime::new(0));
        state.runtime_config.write().await.enable_tls_interception = false;
        let server =
            ProxyServer::new(ProxyConfig::default()).with_admin_state_shared(state.clone());
        let hy = &listeners.quic[0];
        let addr = hy.endpoint.local_addr().unwrap();
        let ca = hy.identity.ca.certificate_der().unwrap();
        let tuic = &listeners.quic[1];
        let tuic_addr = tuic.endpoint.local_addr().unwrap();
        let tuic_ca = tuic.identity.ca.certificate_der().unwrap();
        let task = tokio::spawn(async move { listeners.serve(&server).await });
        for protocol in ["hysteria2", "tuic"] {
            let report = check_ready(&state, protocol).await;
            for layer in [
                report.client,
                report.quic_tls,
                report.auth,
                report.tcp,
                report.udp,
            ] {
                assert!(
                    matches!(layer, Layer::Passed { .. }),
                    "{protocol} {report:?}"
                );
            }
            assert_eq!(report.reason, None);
        }
        // Verify real-time QUIC metrics captured both inbound protocols with
        // anonymous IDs, stage flags, payload bytes, and sanitized snapshots.
        let page = state.quic_metrics.list(
            Some(bifrost_vpn_control::quic_metrics::QuicHopRole::Inbound),
            None,
            true,
            1,
            20,
        );
        assert!(
            page.total >= 2,
            "expected inbound QUIC metrics for both protocols"
        );
        for proto in [
            bifrost_vpn_control::quic_metrics::QuicProtocol::Hysteria2,
            bifrost_vpn_control::quic_metrics::QuicProtocol::Tuic,
        ] {
            let item = page
                .items
                .iter()
                .find(|s| s.protocol == proto && s.stages.forward_ok)
                .unwrap_or_else(|| panic!("missing forwarding metric for {proto:?}"));
            assert!(item.id.starts_with("qc-"));
            assert!(item.stages.handshake_ok);
            assert!(item.stages.auth_ok);
            assert!(item.handshake_ms.is_some());
            assert!(item.auth_ms.is_some());
            assert!(item.total_streams >= 1);
            let latest = item.latest.as_ref().expect("latest sample");
            assert!(latest.direction.client_upload_payload_bytes >= 16);
            assert!(latest.direction.client_download_payload_bytes >= 16);
            let detail = state.quic_metrics.detail(&item.id).unwrap();
            let raw = serde_json::to_string(&detail).unwrap();
            assert!(!raw.contains(PASSWORD));
            assert!(!raw.contains("local-check"));
            assert!(!raw.contains(ID));
        }
        let probe = |name: &str, destination| {
            quic::Loopback::new(
                "hysteria2",
                destination,
                name.to_owned(),
                ca.clone(),
                None,
                state.policies.clone(),
            )
        };
        let result = probe("localhost", addr).run().await;
        assert!(matches!(result.quic_tls, Layer::Passed { .. }));
        assert_eq!(result.reason, Some(Reason::NoTestAccount));
        assert_eq!([result.auth, result.tcp, result.udp], [Layer::Unknown; 3]);
        let result = probe("wrong.test", addr).run().await;
        assert_eq!(result.quic_tls, Layer::Failed);
        assert_eq!([result.auth, result.tcp, result.udp], [Layer::Unknown; 3]);
        // A responding TLS endpoint and a successful credential check are
        // different observations. Use a local client with stale credentials.
        for (protocol, id, addr, ca) in [
            ("hysteria2", "tester", addr, ca.clone()),
            ("tuic", ID, tuic_addr, tuic_ca),
        ] {
            let stale = Arc::new(bifrost_policy::policy::Center::default());
            stale.devices.attach(
                protocol,
                addr.port(),
                bifrost_policy::policy::devices::Endpoint::ReadOnly,
                vec![(id.into(), "old-password".into())],
            );
            let result = quic::Loopback::new(
                protocol,
                addr,
                "localhost".into(),
                ca,
                Some(id.into()),
                stale,
            )
            .run()
            .await;
            assert!(matches!(result.quic_tls, Layer::Passed { .. }));
            assert_eq!(result.auth, Layer::Failed, "{protocol} {result:?}");
            assert_eq!([result.tcp, result.udp], [Layer::Unknown; 2]);
        }
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let result = probe("localhost", silent.local_addr().unwrap()).run().await;
        assert_eq!(result.quic_tls, Layer::Timeout);
        assert_eq!(
            [result.client, result.auth, result.tcp, result.udp],
            [Layer::Unknown; 4]
        );

        let result = probe("localhost", "192.0.2.9:8445".parse().unwrap())
            .run()
            .await;
        assert_eq!(result.reason, Some(Reason::NoLoopback));
        assert_eq!(result.client, Layer::Unknown);
        task.abort();
        let _ = task.await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn quic_health_tcp_denial_does_not_hide_a_real_udp_reply() {
    struct DenyTcp;
    impl crate::server::RulesResolver for DenyTcp {
        fn resolve_with_context(
            &self,
            _: &str,
            method: &str,
            _: &std::collections::HashMap<String, String>,
            _: &std::collections::HashMap<String, String>,
        ) -> crate::server::ResolvedRules {
            crate::server::ResolvedRules {
                route_unavailable: method == "CONNECT",
                ..Default::default()
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let listeners = configured(
        dir.path(),
        &[
            ("BIFROST_HYSTERIA2_LISTEN", "127.0.0.1:0"),
            ("BIFROST_HYSTERIA2_NAME", "localhost"),
            ("BIFROST_HYSTERIA2_USERS", r#"{"test":"local-only"}"#),
            ("BIFROST_HYSTERIA2_PROBE_USER", "test"),
        ],
    )
    .await
    .unwrap();
    let state = Arc::new(crate::runtime::ProxyRuntime::new(0));
    let server = ProxyServer::new(ProxyConfig::default())
        .with_rules(Arc::new(DenyTcp))
        .with_admin_state_shared(state.clone());
    let task = tokio::spawn(async move { listeners.serve(&server).await });
    let report = check_ready(&state, "hysteria2").await;
    assert!(matches!(report.auth, Layer::Passed { .. }), "{report:?}");
    assert_eq!(report.tcp, Layer::Failed);
    assert!(matches!(report.udp, Layer::Passed { .. }), "{report:?}");
    task.abort();
    let _ = task.await;
}
