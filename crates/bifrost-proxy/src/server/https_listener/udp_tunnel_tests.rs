use super::*;
use bytes::Bytes;
use quinn::{crypto::rustls::QuicClientConfig, Connection, Endpoint};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UdpSocket,
    time::timeout,
};
use uuid::Uuid;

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
        let state = Arc::new(bifrost_admin::AdminState::new(0));
        let server =
            ProxyServer::new(ProxyConfig::default()).with_admin_state_shared(state.clone());
        let task = tokio::spawn(async move { listeners.serve(&server).await });
        for (i, (endpoint, addr)) in endpoints.into_iter().enumerate() {
            for password in [PASSWORD, "wrong"] {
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
                    check_udp(&c, true, false).await;
                } else {
                    auth_tuic(&c, password).await;
                    if password != PASSWORD {
                        c.closed().await;
                        continue;
                    }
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
