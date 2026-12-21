use super::*;
use bytes::Bytes;
use quinn::{crypto::rustls::QuicClientConfig, Connection, Endpoint};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    time::timeout,
};
use uuid::Uuid;

mod health;

const ID: &str = "0fd10db7-a125-4dff-94db-0a08ad2804ea";
const PASSWORD: &str = "local-test-only";

async fn configured(dir: &Path, vars: &[(&str, &str)]) -> Result<ExtraListeners> {
    ExtraListeners::load(dir, |name| {
        vars.iter()
            .find(|(k, _)| name == *k)
            .map(|(_, v)| (*v).to_string())
    })
    .await
}
#[tokio::test]
async fn reject_ambiguous_or_missing_auth() {
    let dir = tempfile::tempdir().unwrap();
    let hy = [
        ("BIFROST_HYSTERIA2_LISTEN", "127.0.0.1:0"),
        ("BIFROST_HYSTERIA2_NAME", "localhost"),
        ("BIFROST_HYSTERIA2_USERS", r#"{"one":"secret"}"#),
        ("BIFROST_HYSTERIA2_PASSWORD", PASSWORD),
    ];
    for settings in [&hy[..2], &hy[..]] {
        assert!(configured(dir.path(), settings).await.is_err());
    }
    assert!(configured(dir.path(), &hy[..3]).await.is_ok());
    let mut shared = hy;
    shared[2] = ("BIFROST_UNUSED", "");
    assert!(configured(dir.path(), &shared).await.is_ok());
    let tu = [
        ("BIFROST_TUIC_LISTEN", "127.0.0.1:0"),
        ("BIFROST_TUIC_NAME", "localhost"),
        ("BIFROST_TUIC_USERS", r#"{"bad":"secret"}"#),
    ];
    for settings in [&tu[..2], &tu[..]] {
        let e = configured(dir.path(), settings).await.err().unwrap();
        assert!(!e.to_string().contains("secret"));
    }
    let duplicate = vec![
        (ID.to_string(), "first".to_string()),
        (ID.to_uppercase(), "second".to_string()),
    ];
    assert!(quic::Auth::tuic(duplicate).is_err());
    assert!(
        configured(dir.path(), &[("BIFROST_WIREGUARD_LISTEN", "127.0.0.1:0")])
            .await
            .is_err()
    );
}

fn endpoint(q: &QuicListener) -> (Endpoint, SocketAddr) {
    let mut tls = (*bifrost_tls::TlsConfig::build_client_config_with_custom_ca(vec![q
        .identity
        .ca
        .certificate_der()
        .unwrap()])
    .unwrap())
    .clone();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(
        QuicClientConfig::try_from(tls).unwrap(),
    )));
    (endpoint, q.endpoint.local_addr().unwrap())
}

async fn auth_tuic(c: &Connection, password: &str) {
    let id = Uuid::parse_str(ID).unwrap();
    let mut token = [0; 32];
    c.export_keying_material(&mut token, id.as_bytes(), password.as_bytes())
        .unwrap();
    let mut stream = c.open_uni().await.unwrap();
    stream.write_all(&[5, 0]).await.unwrap();
    stream.write_all(id.as_bytes()).await.unwrap();
    stream.write_all(&token).await.unwrap();
    stream.finish().unwrap();
}
async fn check_tcp(c: &Connection, hy: bool) {
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = target.local_addr().unwrap();
    let (mut send, mut recv) = c.open_bi().await.unwrap();
    let mut header = if hy {
        let dst = addr.to_string();
        let mut b = vec![0x44, 1, dst.len() as u8];
        b.extend(dst.as_bytes());
        b.push(0);
        b
    } else {
        let mut b = vec![5, 1, 1, 127, 0, 0, 1];
        b.extend(addr.port().to_be_bytes());
        b
    };
    header.extend(b"payload");
    send.write_all(&header).await.unwrap();
    send.finish().unwrap();
    let (mut peer, _) = target.accept().await.unwrap();
    let mut request = [0; 7];
    peer.read_exact(&mut request).await.unwrap();
    assert_eq!(&request, b"payload");
    peer.write_all(b"reply").await.unwrap();
    peer.shutdown().await.unwrap();
    if hy {
        let mut response = [1; 3];
        recv.read_exact(&mut response).await.unwrap();
        assert_eq!(response, [0; 3]);
    }
    assert_eq!(recv.read_to_end(100).await.unwrap(), b"reply");
}
// All destinations are resolved locally. The IP decision on port 80 is
// independent of application bytes. A name can select a rewrite on port 443.
struct StatusRoutes(SocketAddr);
impl crate::server::RulesResolver for StatusRoutes {
    fn network_features(&self) -> crate::server::NetworkFeatures {
        crate::server::NetworkFeatures {
            sniff: Some(true),
            ..Default::default()
        }
    }

    fn resolve_with_context(
        &self,
        url: &str,
        _: &str,
        _: &std::collections::HashMap<String, String>,
        _: &std::collections::HashMap<String, String>,
    ) -> crate::server::ResolvedRules {
        use crate::server::ResolvedRules;
        match url {
            "http://127.0.0.1:80/" | "https://route.test:443/" => ResolvedRules {
                host: Some(self.0.to_string()),
                ..Default::default()
            },
            "http://127.0.0.1:81/" => ResolvedRules {
                subscription_unavailable: true,
                host: Some(self.0.to_string()),
                ..Default::default()
            },
            "https://blocked.test:443/" | "http://127.0.0.1:82/" => ResolvedRules {
                route_unavailable: true,
                ..Default::default()
            },
            _ => ResolvedRules::default(),
        }
    }
}

async fn hy_request(
    c: &Connection,
    dst: &str,
    early: &[u8],
) -> (quinn::SendStream, quinn::RecvStream) {
    let (mut send, recv) = c.open_bi().await.unwrap();
    let mut header = vec![0x44, 1, dst.len() as u8];
    header.extend(dst.as_bytes());
    header.push(0);
    header.extend_from_slice(early);
    send.write_all(&header).await.unwrap();
    (send, recv)
}

async fn check_hysteria_status(c: &Connection, origin: &TcpListener) {
    // A standard client leaves its write half open and waits for the status.
    for dst in ["127.0.0.1:80", "route.test:443"] {
        let (mut send, mut recv) = hy_request(c, dst, &[]).await;
        let mut status = [1; 3];
        recv.read_exact(&mut status).await.unwrap();
        assert_eq!(status, [0; 3]);
        let (mut peer, _) = origin.accept().await.unwrap();
        peer.write_all(b"ready").await.unwrap();
        let mut data = [0; 5];
        recv.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"ready");
        send.write_all(b"hello").await.unwrap();
        peer.read_exact(&mut data).await.unwrap();
        assert_eq!(&data, b"hello");
        peer.shutdown().await.unwrap();
        send.finish().unwrap();
        assert!(recv.read_to_end(16).await.unwrap().is_empty());
    }

    // The name is optional. Without one, keep the IP destination and
    // forward any buffered prefix exactly once after the status.
    let ip = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dst = ip.local_addr().unwrap().to_string();
    for early in [
        &b""[..],
        &b"GET / HTTP/1.1\r\n"[..],
        &b"GET / HTTP/1.1\r\nHost: other.test\r\n\r\n"[..],
    ] {
        let (mut send, mut recv) = hy_request(c, &dst, early).await;
        let mut status = [1; 3];
        recv.read_exact(&mut status).await.unwrap();
        assert_eq!(status, [0; 3]);
        send.write_all(b"next").await.unwrap();
        send.finish().unwrap();
        let (mut peer, _) = ip.accept().await.unwrap();
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, [early, b"next"].concat());
        peer.shutdown().await.unwrap();
        assert!(recv.read_to_end(16).await.unwrap().is_empty());
    }

    // An unavailable selection or required subscription stays terminal.
    let named = b"GET / HTTP/1.1\r\nHost: route.test\r\n\r\n";
    for (dst, data) in [
        ("127.0.0.1:81", &b""[..]),
        ("127.0.0.1:82", &named[..]),
        ("blocked.test:443", &b""[..]),
        (
            "127.0.0.1:443",
            &b"GET / HTTP/1.1\r\nHost: blocked.test\r\n\r\n"[..],
        ),
    ] {
        let (_send, mut recv) = hy_request(c, dst, data).await;
        assert_eq!(recv.read_to_end(16).await.unwrap(), [1, 0, 0]);
    }

    // Pipelined HTTP and TLS still select by name and replay exactly once.
    let cfg = rustls::ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let mut tls =
        rustls::ClientConnection::new(Arc::new(cfg), "route.test".try_into().unwrap()).unwrap();
    let mut hello = Vec::new();
    tls.write_tls(&mut hello).unwrap();
    for data in [
        b"GET / HTTP/1.1\r\nHost: route.test\r\n\r\n".as_slice(),
        &hello,
    ] {
        let (mut send, mut recv) = hy_request(c, "127.0.0.1:443", data).await;
        let mut status = [1; 3];
        recv.read_exact(&mut status).await.unwrap();
        assert_eq!(status, [0; 3]);
        send.finish().unwrap();
        let (mut peer, _) = origin.accept().await.unwrap();
        let mut bytes = Vec::new();
        peer.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, data);
        peer.write_all(b"ok").await.unwrap();
        peer.shutdown().await.unwrap();
        assert_eq!(recv.read_to_end(16).await.unwrap(), b"ok");
    }
}

async fn check_udp(c: &Connection, hy: bool, reliable: bool) {
    let origin = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = origin.local_addr().unwrap();
    let mut request = if hy {
        let text = addr.to_string();
        let mut v = vec![0, 0, 0, 8, 0, 1, 0, 1, text.len() as u8];
        v.extend(text.as_bytes());
        v
    } else {
        let mut v = vec![5, 2, 0, 8, 0, 1, 1, 0, 0, 4, 1, 127, 0, 0, 1];
        v.extend(addr.port().to_be_bytes());
        v
    };
    request.extend(b"ping");
    for _ in 0..2 {
        if reliable {
            let mut stream = c.open_uni().await.unwrap();
            stream.write_all(&request).await.unwrap();
            stream.finish().unwrap();
        } else {
            c.send_datagram(request.clone().into()).unwrap();
        }
        let mut data = [0; 64];
        let (n, src) = origin.recv_from(&mut data).await.unwrap();
        assert_eq!(&data[..n], b"ping");
        origin.send_to(b"pong", src).await.unwrap();
        let response = if reliable {
            c.accept_uni()
                .await
                .unwrap()
                .read_to_end(100)
                .await
                .unwrap()
        } else {
            c.read_datagram().await.unwrap().to_vec()
        };
        assert!(response.ends_with(b"pong"));
        assert_eq!(&response[..4], &request[..4]);
    }
    if !hy {
        let mut close = c.open_uni().await.unwrap();
        close.write_all(&[5, 3, 0, 8]).await.unwrap();
        close.finish().unwrap();
        c.send_datagram(Bytes::from_static(&[5, 4])).unwrap();
    }
}
#[tokio::test]
async fn quic_tcp_udp_and_authentication() {
    timeout(Duration::from_secs(12), async {
        let dir = tempfile::tempdir().unwrap();
        let user = format!(r#"{{"{ID}":"{PASSWORD}"}}"#);
        let listeners = configured(
            dir.path(),
            &[
                ("BIFROST_TUIC_LISTEN", "127.0.0.1:0"),
                ("BIFROST_TUIC_NAME", "localhost"),
                ("BIFROST_TUIC_USERS", &user),
                ("BIFROST_HYSTERIA2_LISTEN", "127.0.0.1:0"),
                ("BIFROST_HYSTERIA2_NAME", "localhost"),
                ("BIFROST_HYSTERIA2_PASSWORD", PASSWORD),
            ],
        )
        .await
        .unwrap();
        let endpoints: Vec<_> = listeners.quic.iter().map(endpoint).collect();
        let cm = Arc::new(bifrost_storage::ConfigManager::new(dir.path().into()).unwrap());
        let mut admin = bifrost_admin::AdminState::new(0);
        admin.config_manager = Some(cm.clone());
        let state = Arc::new(admin);
        // This test checks byte-for-byte relay, including a complete HTTP
        // request. Match CLI defaults instead of AdminState's test default.
        state.runtime_config.write().await.enable_tls_interception = false;
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = ProxyServer::new(ProxyConfig::default())
            .with_rules(Arc::new(StatusRoutes(origin.local_addr().unwrap())))
            .with_admin_state_shared(state.clone());
        let task = tokio::spawn(async move { listeners.serve(&server).await });
        for (i, (endpoint, addr)) in endpoints.into_iter().enumerate() {
            use bifrost_storage::CongestionControl::{Auto, Bbr, Cubic, NewReno};
            for (password, algorithm) in [
                (PASSWORD, Auto),
                (PASSWORD, if i == 0 { Cubic } else { NewReno }),
                ("wrong", Bbr),
            ] {
                let old = cm.vpn_quic().await;
                let mut next = old;
                if i == 0 {
                    next.hysteria2.congestion_control = algorithm;
                } else {
                    next.tuic.congestion_control = algorithm;
                }
                assert!(cm.replace_vpn_quic(old, next).await.unwrap());
                let c = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                if i == 0 {
                    let (_driver, mut sender) =
                        h3::client::new(h3_quinn::Connection::new(c.clone()))
                            .await
                            .unwrap();
                    let req = hyper::Request::post("https://hysteria/auth")
                        .header("hysteria-auth", password)
                        .body(())
                        .unwrap();
                    let mut stream = sender.send_request(req).await.unwrap();
                    stream.finish().await.unwrap();
                    let reply = stream.recv_response().await;
                    if password != PASSWORD {
                        if let Ok(r) = reply {
                            assert_eq!(r.status(), 404);
                        }
                        continue;
                    }
                    assert_eq!(reply.unwrap().status(), 233);
                    check_tcp(&c, true).await;
                    check_hysteria_status(&c, &origin).await;
                    check_udp(&c, true, false).await;
                } else {
                    auth_tuic(&c, password).await;
                    if password != PASSWORD {
                        c.closed().await;
                        continue;
                    }
                    // Even an unbound account hits the internal service; it
                    // never attempts to resolve the virtual name through DNS.
                    let (mut send, mut recv) = c.open_bi().await.unwrap();
                    let host = b"rules.bifrost.invalid";
                    let mut bytes = vec![5, 1, 0, host.len() as u8];
                    bytes.extend(host);
                    bytes.extend(80u16.to_be_bytes());
                    bytes.extend(
                        b"GET /v1/rules?rule=local HTTP/1.1\r\nHost: rules.bifrost.invalid\r\n\r\n",
                    );
                    send.write_all(&bytes).await.unwrap();
                    let reply = recv.read_to_end(4096).await.unwrap();
                    assert!(reply.starts_with(b"HTTP/1.1 404"));
                    check_tcp(&c, false).await;
                    check_udp(&c, false, false).await;
                    check_udp(&c, false, true).await;
                }
                c.close(0u32.into(), b"");
            }
        }
        assert_eq!(state.proxy_certificates.read().len(), 2);
        task.abort();
    })
    .await
    .unwrap()
}
