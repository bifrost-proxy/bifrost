use super::super::routing::{self, DatagramRouter, Next};
use super::*;
use crate::{DnsResolver, ResolvedRules};
use std::collections::HashMap;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    time::timeout,
};

struct AccountRoute;
impl RulesResolver for AccountRoute {
    fn resolve_with_context(
        &self,
        url: &str,
        _: &str,
        _: &HashMap<String, String>,
        _: &HashMap<String, String>,
    ) -> ResolvedRules {
        ResolvedRules {
            proxy: Some(
                if url.contains("other.test") {
                    "https://different.test"
                } else {
                    "https://edge.test"
                }
                .into(),
            ),
            ..Default::default()
        }
    }
}
#[tokio::test]
async fn vpn_inspection_preserves_account_route_and_explicit_ip_precedence() {
    let (mut p, _) = setup();
    p.rules = Arc::new(AccountRoute);
    assert!(p.select(&dest(), "app.test", true).await.unwrap().is_some());
    assert!(p
        .select(&dest(), "other.test", true)
        .await
        .unwrap()
        .is_none());
}

struct Mock;
impl RulesResolver for Mock {
    fn resolve_with_context(
        &self,
        url: &str,
        _: &str,
        _: &HashMap<String, String>,
        _: &HashMap<String, String>,
    ) -> ResolvedRules {
        ResolvedRules {
            status_code: url.ends_with("/blocked").then_some(451),
            route_unavailable: url.contains("denied.test"),
            tls_intercept: url.contains("pass.test").then_some(false),
            ..Default::default()
        }
    }
}

fn setup() -> (Peer, rustls::ClientConfig) {
    crate::ensure_crypto_provider();
    let ca = Arc::new(bifrost_tls::ca::generate_root_ca().unwrap());
    let cert = ca.certificate_der().unwrap();
    let tls = Arc::new(TlsConfig {
        ca_cert: Some(cert.to_vec()),
        cert_generator: Some(Arc::new(bifrost_tls::DynamicCertGenerator::new(ca))),
        ..Default::default()
    });
    let client =
        (*bifrost_tls::TlsConfig::build_client_config_with_custom_ca(vec![cert]).unwrap()).clone();
    let inspector = Arc::new(Inspector {
        dns: Arc::new(DnsResolver::new(false)),
        port: 18443,
        state: Arc::new(AdminState::new(19455)),
        tls,
        push: None,
        verbose: false,
    });
    let rules: Arc<dyn RulesResolver> = Arc::new(Mock);
    (
        peer(
            &Some(inspector),
            &rules,
            "trojan",
            "tester",
            "192.0.2.12:1200".parse().unwrap(),
        )
        .unwrap(),
        client,
    )
}
fn dest() -> Address {
    Address::SocketAddress("192.0.2.1:443".parse().unwrap())
}

#[tokio::test]
async fn vpn_inspection_respects_live_policy_and_protects_control_plane() {
    let (p, _) = setup();
    let state = &p.inspector.state;
    assert!(p.enabled().await);
    assert!(p.select(&dest(), "denied.test", true).await.is_err());
    for host in ["bifrost.local", "bad name", "pass.test"] {
        assert!(p.select(&dest(), host, true).await.unwrap().is_none())
    }
    let t = Address::DomainNameAddress("app.test".into(), 443);
    assert!(p
        .select(&t, "different.test", true)
        .await
        .unwrap()
        .is_none());
    let h = p.select(&t, "app.test", true).await.unwrap().unwrap();
    assert_eq!(h.context().port, 18443);
    for request in [
        Request::get("https://different.test/").body(()).unwrap(),
        Request::get("/")
            .header("Host", "app.test:444")
            .body(())
            .unwrap(),
        Request::get("/_bifrost/api/devtools/bridge/foo")
            .body(())
            .unwrap(),
        Request::connect("app.test:443").body(()).unwrap(),
    ] {
        assert!(!h.allowed(&request))
    }
    state.runtime_config.write().await.enable_tls_interception = false;
    assert!(!p.enabled().await);
    assert!(p.select(&t, "app.test", true).await.unwrap().is_none());
    state
        .runtime_config
        .write()
        .await
        .intercept_include
        .push("app.test".into());
    assert!(p.select(&t, "app.test", true).await.unwrap().is_some());
    state
        .runtime_config
        .write()
        .await
        .intercept_exclude
        .push("app.test".into());
    assert!(p.select(&t, "app.test", true).await.unwrap().is_none());
}

async fn blocked(mut s: impl AsyncRead + AsyncWrite + Unpin) {
    s.write_all(b"GET /blocked HTTP/1.1\r\nHost: app.test\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut buf = [0; 12];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"HTTP/1.1 451");
}
#[tokio::test]
async fn vpn_inspection_plain_and_tls_reuse_interception_rules() {
    for tls in [false, true] {
        let (p, mut client) = setup();
        let (s, mut inbound) = tokio::io::duplex(65536);
        let server = async {
            let next = routing::connect(
                &mut inbound,
                p.rules.as_ref(),
                &DnsResolver::new(false),
                dest(),
                "test",
                Some(&p),
            )
            .await
            .unwrap();
            let Next::Inspect(http) = next else {
                panic!("expected HTTP")
            };
            http.tcp(inbound).await
        };
        let user = async {
            if tls {
                client.alpn_protocols = vec![b"http/1.1".to_vec()];
                let socket = tokio_rustls::TlsConnector::from(Arc::new(client))
                    .connect("app.test".try_into().unwrap(), s)
                    .await
                    .unwrap();
                blocked(socket).await
            } else {
                blocked(s).await
            }
        };
        timeout(Duration::from_secs(8), async {
            let (_, ()) = tokio::join!(Box::pin(server), user);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn vpn_inspection_real_http3_over_datagram_router() {
    let (p, mut tls) = setup();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let cfg = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(cfg)));
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let relay = tokio::spawn(async move {
        let dns = DnsResolver::new(false);
        let mut router = DatagramRouter::new().with_peer(Some(p.clone()));
        let mut buf = [0; 65535];
        let mut peer = None;
        loop {
            tokio::select! {
                msg=socket.recv_from(&mut buf)=>{
                    let (n,from)=msg.unwrap();
                    peer=Some(from);
                    assert!(router.direct(p.rules.as_ref(),&dns,p.client,dest(),&buf[..n]).await.unwrap().is_none(),"must not go direct");
                }
                Some((target,data))=router.replies.recv()=>{
                    assert_eq!(target,dest());
                    socket.send_to(&data,peer.unwrap()).await.unwrap();
                }
            }
        }
    });
    timeout(Duration::from_secs(10), async {
        let c = endpoint.connect(addr, "app.test").unwrap().await.unwrap();
        let (mut driver, mut sender) = h3::client::new(h3_quinn::Connection::new(c)).await.unwrap();
        let drive = tokio::spawn(async move { driver.wait_idle().await });
        for (host, code) in [
            ("app.test", 451),
            ("different.test", 421),
            ("app.test", 451),
        ] {
            let mut req = sender
                .send_request(
                    Request::post(format!("https://{host}/blocked"))
                        .header("content-length", "4")
                        .body(())
                        .unwrap(),
                )
                .await
                .unwrap();
            req.send_data(bytes::Bytes::from_static(b"data"))
                .await
                .unwrap();
            req.finish().await.unwrap();
            assert_eq!(req.recv_response().await.unwrap().status(), code);
            while req.recv_data().await.unwrap().is_some() {}
        }
        drive.abort();
    })
    .await
    .unwrap();
    relay.abort();
}

#[tokio::test]
async fn http3_ingress_delivers_data_and_optional_trailers_once() {
    use bytes::Bytes;
    use http_body_util::BodyExt;
    let (peer, mut client) = setup();
    client.alpn_protocols = vec![b"h3".to_vec()];
    let tls = peer
        .inspector
        .tls
        .resolve_server_config("app.test", &[b"h3".to_vec()])
        .unwrap();
    let server_crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap();
    let server = quinn::Endpoint::server(
        quinn::ServerConfig::with_crypto(Arc::new(server_crypto)),
        "127.0.0.1:0".parse().unwrap(),
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    let cfg = quinn::crypto::rustls::QuicClientConfig::try_from(client).unwrap();
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(cfg)));
    let send = async {
        let conn = endpoint.connect(addr, "app.test").unwrap().await.unwrap();
        let (mut driver, mut sender) = h3::client::new(h3_quinn::Connection::new(conn))
            .await
            .unwrap();
        let drive = tokio::spawn(async move { driver.wait_idle().await });
        for with_trailers in [true, false] {
            let mut stream = sender
                .send_request(Request::post("https://app.test/upload").body(()).unwrap())
                .await
                .unwrap();
            stream.send_data(Bytes::from_static(b"body")).await.unwrap();
            if with_trailers {
                let mut headers = hyper::HeaderMap::new();
                headers.insert("x-upload-state", "complete".parse().unwrap());
                stream.send_trailers(headers).await.unwrap();
            }
            stream.finish().await.unwrap();
            assert_eq!(stream.recv_response().await.unwrap().status(), 200);
            assert!(stream.recv_data().await.unwrap().is_none());
        }
        endpoint.close(0u32.into(), b"complete");
        drive.abort();
    };
    let receive = async {
        let conn = server.accept().await.unwrap().await.unwrap();
        let mut connection: h3::server::Connection<_, Bytes> = h3::server::builder()
            .build(h3_quinn::Connection::new(conn))
            .await
            .unwrap();
        for with_trailers in [true, false] {
            let request = connection.accept().await.unwrap().unwrap();
            let (_, stream) = request.resolve_request().await.unwrap();
            let (mut reply, recv) = stream.split();
            let mut body = h3_in::request_body(recv);
            let frame = body.frame().await.unwrap().unwrap();
            assert_eq!(frame.into_data().unwrap(), "body");
            if with_trailers {
                let trailers = body
                    .frame()
                    .await
                    .unwrap()
                    .unwrap()
                    .into_trailers()
                    .unwrap();
                assert_eq!(trailers["x-upload-state"], "complete");
            }
            assert!(body.frame().await.is_none());
            reply.send_response(Response::new(())).await.unwrap();
            reply.finish().await.unwrap();
        }
        // Drive the connection until the peer has consumed both replies.
        let _ = connection.accept().await;
    };
    timeout(Duration::from_secs(10), async {
        tokio::join!(receive, send);
    })
    .await
    .unwrap();
}
