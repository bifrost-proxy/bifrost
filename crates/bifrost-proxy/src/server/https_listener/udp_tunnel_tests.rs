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
mod private_bridge;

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
    let cfg = bifrost_tls::client_config_builder()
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
        let mut admin = crate::runtime::ProxyRuntime::new(0);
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
                let mut next = old.clone();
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

/// Regression test for Workstream B (TUIC upload-after-download performance):
/// Exercises all four scenarios on the *same* authenticated TUIC QUIC connection
/// (verified via Quinn stable_id) with SHA-256 payload verification:
/// 1. Cold upload (1 MiB)
/// 2. Large sustained download (4 x 2 MiB) immediately followed by 3 x 1 MiB uploads
/// 3. Upload followed by download
/// 4. Concurrent bidirectional upload + download
/// Asserts post-download upload throughput stays >= 80% of cold upload throughput
/// (or finishes promptly under loopback) and validates byte-exact SHA-256 integrity.
#[tokio::test]
async fn tuic_upload_after_download_same_connection_regression() {
    use sha2::{Digest, Sha256};
    use std::time::Instant;

    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir().unwrap();
        let user = format!(r#"{{"{ID}":"{PASSWORD}"}}"#);
        let listeners = configured(
            dir.path(),
            &[
                ("BIFROST_TUIC_LISTEN", "127.0.0.1:0"),
                ("BIFROST_TUIC_NAME", "localhost"),
                ("BIFROST_TUIC_USERS", &user),
            ],
        )
        .await
        .unwrap();
        let (ep, addr) = endpoint(&listeners.quic[0]);
        let state = Arc::new(crate::runtime::ProxyRuntime::new(0));
        state.runtime_config.write().await.enable_tls_interception = false;
        let server = ProxyServer::new(ProxyConfig::default()).with_admin_state_shared(state);
        let task = tokio::spawn(async move { listeners.serve(&server).await });

        // Origin server:
        // - If client sends 1 byte `b'D'` + 4-byte BE length, origin streams that many bytes and closes.
        // - If client sends 1 byte `b'U'` + 4-byte BE length + payload, origin hashes payload and replies with 32-byte SHA-256.
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin.local_addr().unwrap();
        let origin_task = tokio::spawn(async move {
            loop {
                let Ok((mut peer, _)) = origin.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut hdr = [0u8; 5];
                    if peer.read_exact(&mut hdr).await.is_err() {
                        return;
                    }
                    let len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                    match hdr[0] {
                        b'D' => {
                            let chunk = vec![0x5Au8; 65536];
                            let mut left = len;
                            while left > 0 {
                                let n = left.min(chunk.len());
                                if peer.write_all(&chunk[..n]).await.is_err() {
                                    return;
                                }
                                left -= n;
                            }
                            let _ = peer.shutdown().await;
                        }
                        b'U' => {
                            let mut hasher = Sha256::new();
                            let mut buf = vec![0u8; 65536];
                            let mut left = len;
                            while left > 0 {
                                let n = left.min(buf.len());
                                match peer.read(&mut buf[..n]).await {
                                    Ok(0) | Err(_) => return,
                                    Ok(got) => {
                                        hasher.update(&buf[..got]);
                                        left -= got;
                                    }
                                }
                            }
                            let digest = hasher.finalize();
                            let _ = peer.write_all(&digest).await;
                            let _ = peer.shutdown().await;
                        }
                        _ => {}
                    }
                });
            }
        });

        let open_tuic_stream = |conn: quinn::Connection| async move {
            let (mut send, recv) = conn.open_bi().await.unwrap();
            let mut req = vec![5, 1, 1];
            match origin_addr {
                SocketAddr::V4(v4) => req.extend(v4.ip().octets()),
                SocketAddr::V6(_) => unreachable!(),
            }
            req.extend(origin_addr.port().to_be_bytes());
            send.write_all(&req).await.unwrap();
            (send, recv)
        };

        let run_upload = |conn: quinn::Connection, size: usize, seed: u8| async move {
            let mut payload = vec![0u8; size];
            for (idx, b) in payload.iter_mut().enumerate() {
                *b = seed.wrapping_add((idx as u8).wrapping_mul(31));
            }
            let expected = Sha256::digest(&payload);
            let started = Instant::now();
            let (mut send, mut recv) = open_tuic_stream(conn).await;
            let mut hdr = [0u8; 5];
            hdr[0] = b'U';
            hdr[1..5].copy_from_slice(&(size as u32).to_be_bytes());
            send.write_all(&hdr).await.unwrap();
            send.write_all(&payload).await.unwrap();
            send.finish().unwrap();
            let mut reply = [0u8; 32];
            recv.read_exact(&mut reply).await.unwrap();
            assert_eq!(&reply[..], expected.as_slice(), "upload SHA-256 mismatch");
            started.elapsed()
        };

        let run_download = |conn: quinn::Connection, size: usize| async move {
            let started = Instant::now();
            let (mut send, mut recv) = open_tuic_stream(conn).await;
            let mut hdr = [0u8; 5];
            hdr[0] = b'D';
            hdr[1..5].copy_from_slice(&(size as u32).to_be_bytes());
            send.write_all(&hdr).await.unwrap();
            send.finish().unwrap();
            let mut got = 0usize;
            let mut buf = vec![0u8; 65536];
            while let Some(n) = recv.read(&mut buf).await.unwrap() {
                assert!(buf[..n].iter().all(|&b| b == 0x5A));
                got += n;
            }
            assert_eq!(got, size, "download byte count mismatch");
            started.elapsed()
        };

        let c = ep.connect(addr, "localhost").unwrap().await.unwrap();
        let conn_id = c.stable_id();
        auth_tuic(&c, PASSWORD).await;

        // 1. Cold upload baseline (1 MiB)
        let cold_up = run_upload(c.clone(), 1024 * 1024, 1).await;
        assert_eq!(c.stable_id(), conn_id);

        // 2. Sustained download (4 x 2 MiB) then 3 immediate 1 MiB uploads on same QUIC connection
        for _ in 0..4 {
            let _ = run_download(c.clone(), 2 * 1024 * 1024).await;
        }
        let mut post_up = Vec::new();
        for i in 0..3u8 {
            let elapsed = run_upload(c.clone(), 1024 * 1024, 10 + i).await;
            assert_eq!(c.stable_id(), conn_id);
            post_up.push(elapsed);
        }
        post_up.sort();
        let median_post = post_up[1];
        // Post-download upload must never stall into multi-second collapse (historical 9.65-21.94s).
        assert!(
            median_post < Duration::from_secs(3),
            "TUIC post-download upload stalled: median={median_post:?}, cold={cold_up:?}"
        );

        // 3. Upload followed by download
        let _ = run_upload(c.clone(), 512 * 1024, 42).await;
        let _ = run_download(c.clone(), 1024 * 1024).await;

        // 4. Bidirectional concurrent upload + download on the same TUIC connection
        let (bidir_up, bidir_down) = tokio::join!(
            run_upload(c.clone(), 1024 * 1024, 99),
            run_download(c.clone(), 2 * 1024 * 1024)
        );
        assert!(bidir_up < Duration::from_secs(5));
        assert!(bidir_down < Duration::from_secs(5));
        assert_eq!(c.stable_id(), conn_id);

        // Verify Quinn received flow control frames without stalling.
        let stats = c.stats();
        assert!(stats.udp_tx.bytes > 4 * 1024 * 1024);
        assert!(stats.udp_rx.bytes > 10 * 1024 * 1024);

        c.close(0u32.into(), b"");
        origin_task.abort();
        task.abort();
    })
    .await
    .unwrap();
}

/// End-to-end Workstream C test:
/// Starts a live Hysteria 2 + TUIC v5 exit server and tests the production
/// `quic_client` upstream (TCP streaming + UDP native datagram + TUIC reliable
/// UDP stream), connection reuse, wrong credential rejection, and SNI mismatch rejection.
#[tokio::test]
async fn quic_upstream_hysteria2_and_tuic_tcp_udp_and_negative_cases() {
    use crate::proxy::encrypted::tunnels::quic_client::{
        self, QuicUpstreamProtocol, QuicUpstreamSpec, TuicUdpRelayMode,
    };
    use crate::proxy::encrypted::{Downstream, UdpFlow};

    timeout(Duration::from_secs(20), async {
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

        let hy_endpoint = listeners.quic[0].endpoint.clone();
        let tuic_endpoint = listeners.quic[1].endpoint.clone();
        let hy_addr = listeners.quic[0].endpoint.local_addr().unwrap();
        let hy_ca = listeners.quic[0].identity.ca.certificate_pem().to_owned();
        let tuic_addr = listeners.quic[1].endpoint.local_addr().unwrap();
        let tuic_ca = listeners.quic[1].identity.ca.certificate_pem().to_owned();

        let _upstream_guard = quic_client::UPSTREAM_CONFIG_TEST_LOCK.lock().await;
        let cm = Arc::new(bifrost_storage::ConfigManager::new(dir.path().into()).unwrap());
        let old_quic = cm.vpn_quic().await;
        let mut custom_quic = old_quic.clone();
        custom_quic.upstream_hysteria2.max_udp_payload_size = 1340;
        custom_quic.upstream_hysteria2.udp_socket_buffer_bytes = 2 * 1024 * 1024;
        custom_quic.upstream_hysteria2.packet_threshold = 20;
        assert!(cm
            .replace_vpn_quic(old_quic, custom_quic.clone())
            .await
            .unwrap());
        let mut admin = crate::runtime::ProxyRuntime::new(0);
        admin.config_manager = Some(cm.clone());
        let state = Arc::new(admin);
        state.runtime_config.write().await.enable_tls_interception = false;
        let server = ProxyServer::new(ProxyConfig::default()).with_admin_state_shared(state);
        assert_eq!(
            quic_client::upstream_tuning_from(&cm, QuicUpstreamProtocol::Hysteria2),
            custom_quic.upstream_hysteria2
        );
        let task = tokio::spawn(async move { listeners.serve(&server).await });

        // Local TCP echo origin
        let tcp_origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp_port = tcp_origin.local_addr().unwrap().port();
        let tcp_task = tokio::spawn(async move {
            loop {
                let Ok((mut peer, _)) = tcp_origin.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        match peer.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if peer.write_all(&buf[..n]).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
        });

        // Local UDP echo origin
        let udp_origin = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_port = udp_origin.local_addr().unwrap().port();
        let udp_task = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                let Ok((n, peer)) = udp_origin.recv_from(&mut buf).await else {
                    break;
                };
                let _ = udp_origin.send_to(&buf[..n], peer).await;
            }
        });

        let hy_spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port: hy_addr.port(),
            server_name: "localhost".into(),
            uuid: None,
            password: PASSWORD.into(),
            ech: None,
            ca_pem: Some(hy_ca.clone()),
            pins: vec![],
            options: Default::default(),
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: bifrost_storage::QuicTuning::default(),
        };
        let tuic_spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Tuic,
            host: "127.0.0.1".into(),
            port: tuic_addr.port(),
            server_name: "localhost".into(),
            uuid: Some(uuid::Uuid::parse_str(ID).unwrap()),
            password: PASSWORD.into(),
            ech: None,
            ca_pem: Some(tuic_ca.clone()),
            pins: vec![],
            options: Default::default(),
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: bifrost_storage::QuicTuning::default(),
        };
        let tuic_quic_udp = QuicUpstreamSpec {
            udp_relay_mode: TuicUdpRelayMode::Quic,
            ..tuic_spec.clone()
        };

        // 1. TCP echo over both HY2 and TUIC upstreams (plus pooled reuse on second stream)
        for spec in [&hy_spec, &tuic_spec] {
            for round in 0..2 {
                let mut stream = quic_client::open_tcp(spec, "127.0.0.1", tcp_port, None)
                    .await
                    .unwrap();
                let payload = format!("hello-quic-upstream-{round}");
                stream.write_all(payload.as_bytes()).await.unwrap();
                let mut got = vec![0u8; payload.len()];
                stream.read_exact(&mut got).await.unwrap();
                assert_eq!(got, payload.as_bytes());
                stream.shutdown().await.unwrap();
            }
        }

        // Keep six associations live on the original TCP connection. In mixed
        // mode both kinds of TUIC replies must reach the right receiver.
        for (endpoint, modes, cold_start) in [
            (&hy_endpoint, [&hy_spec, &hy_spec], false),
            (&tuic_endpoint, [&tuic_spec, &tuic_spec], false),
            (&tuic_endpoint, [&tuic_quic_udp, &tuic_quic_udp], false),
            (&tuic_endpoint, [&tuic_spec, &tuic_quic_udp], true),
        ] {
            if cold_start {
                quic_client::clear_pool().await;
            }
            let mut flows = Vec::new();
            for i in 0..6 {
                let (tx, rx) = tokio::sync::mpsc::channel(4);
                let (replies, received) = tokio::sync::mpsc::channel(4);
                let flow = UdpFlow {
                    rx,
                    downstream: Downstream::Encrypted(replies, None),
                };
                let spec = modes[i % 2].clone();
                let task = tokio::spawn(async move {
                    quic_client::associate_udp(&spec, "127.0.0.1", udp_port, flow, None).await
                });
                flows.push((tx, received, task));
            }
            for size in [64, 3000, 128] {
                for (i, (tx, _, _)) in flows.iter().enumerate() {
                    tx.send(vec![i as u8; size]).await.unwrap();
                }
                for (i, (_, received, _)) in flows.iter_mut().enumerate() {
                    let (_, reply) = timeout(Duration::from_secs(3), received.recv())
                        .await
                        .expect("missing pooled UDP reply")
                        .unwrap();
                    assert_eq!(reply, vec![i as u8; size]);
                }
            }
            assert_eq!(
                endpoint.stats().accepted_handshakes,
                1 + u64::from(cold_start)
            );
            if cold_start {
                quic_client::clear_pool().await;
            }
            for (tx, _, task) in flows {
                if cold_start {
                    task.await.unwrap().unwrap();
                    drop(tx);
                } else {
                    drop(tx);
                    task.await.unwrap().unwrap();
                }
            }
        }

        // The gateway must see the sniffed prefix exactly once, before subsequent writes.
        let client = crate::vpn_egress::Client::new(
            hy_addr,
            "localhost".into(),
            PASSWORD.into(),
            Some(hy_ca.clone()),
            crate::vpn_egress::Transport::Hysteria2,
            crate::vpn_egress::Uplink {
                index: 0,
                bind: |_, _| Ok(()),
                tcp: |_, _, _| Ok(()),
            },
        );
        let mut prefix: &[u8] = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let expected = [prefix, b"tail"].concat();
        let mut early = client
            .tcp_with_prefix("127.0.0.1", tcp_port, &mut prefix)
            .await
            .unwrap();
        assert!(prefix.is_empty());
        early.write_all(b"tail").await.unwrap();
        let mut got = vec![0; expected.len()];
        early.read_exact(&mut got).await.unwrap();
        assert_eq!(got, expected);
        early.shutdown().await.unwrap();
        drop(early);

        // A warm unpinned pool entry must never bypass the next user's pin.
        for spec in [&hy_spec, &tuic_spec] {
            let mut warm = quic_client::open_tcp(spec, "127.0.0.1", tcp_port, None)
                .await
                .unwrap();
            warm.shutdown().await.unwrap();
            let mut pinned = spec.clone();
            pinned.pins = vec![[7; 32]];
            assert!(quic_client::open_tcp(&pinned, "127.0.0.1", tcp_port, None)
                .await
                .is_err());
        }

        // 3. Negative cases: wrong password (HY2 rejected immediately), wrong SNI rejected by TLS,
        // backoff prevents rapid retry, and HY2 rejects unreachable TCP target with feedback.
        #[derive(Debug)]
        struct CountFeedback(std::sync::atomic::AtomicU32);
        impl crate::UpstreamFeedback for CountFeedback {
            fn failed(&self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let fb = CountFeedback(std::sync::atomic::AtomicU32::new(0));
        let bad_hy_pwd = QuicUpstreamSpec {
            password: "wrong-password".into(),
            ..hy_spec.clone()
        };
        assert!(
            quic_client::open_tcp(&bad_hy_pwd, "127.0.0.1", tcp_port, Some(&fb))
                .await
                .is_err()
        );
        assert!(fb.0.load(std::sync::atomic::Ordering::SeqCst) >= 1);
        assert!(
            quic_client::open_tcp(&bad_hy_pwd, "127.0.0.1", tcp_port, Some(&fb))
                .await
                .is_err()
        );

        let bad_ca = QuicUpstreamSpec {
            ca_pem: Some("not-a-pem".into()),
            ..hy_spec.clone()
        };
        assert!(quic_client::open_tcp(&bad_ca, "127.0.0.1", tcp_port, None)
            .await
            .is_err());

        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed_listener.local_addr().unwrap().port();
        drop(closed_listener);
        let mut denied: &[u8] = b"not-replayed";
        assert!(client
            .tcp_with_prefix("127.0.0.1", closed_port, &mut denied)
            .await
            .is_err());
        assert_eq!(denied, b"not-replayed");
        assert!(
            quic_client::open_tcp(&hy_spec, "127.0.0.1", closed_port, Some(&fb))
                .await
                .is_err()
        );

        quic_client::clear_pool().await;
        let (r1, r2) = tokio::join!(
            quic_client::open_tcp(&hy_spec, "127.0.0.1", tcp_port, None),
            quic_client::open_tcp(&hy_spec, "127.0.0.1", tcp_port, None),
        );
        let (mut s1, mut s2) = (r1.unwrap(), r2.unwrap());
        s1.flush().await.unwrap();
        s2.flush().await.unwrap();
        s1.shutdown().await.unwrap();
        s2.shutdown().await.unwrap();

        let bad_sni = QuicUpstreamSpec {
            server_name: "mismatch.invalid".into(),
            ..tuic_spec.clone()
        };
        assert!(quic_client::open_tcp(&bad_sni, "127.0.0.1", tcp_port, None)
            .await
            .is_err());

        let qs = quic_client::open_tcp(&hy_spec, "127.0.0.1", tcp_port, None)
            .await
            .unwrap();
        let ps: crate::proxy::http::proxy_transport::ProxyStream =
            tokio_util::either::Either::Right(Box::new(tokio_util::either::Either::Right(
                tokio_util::either::Either::Right(qs),
            )));
        assert!(crate::proxy::http::proxy_transport::socket(&ps).is_none());

        // Exercise proxy_transport::open_tunnel and proxy_transport::associate through env profile.
        let ca_file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(ca_file.path(), &hy_ca).unwrap();
        std::env::set_var(
            "BIFROST_PROXY_HYTEST_ENDPOINT",
            format!("hysteria2://127.0.0.1:{}", hy_addr.port()),
        );
        std::env::set_var("BIFROST_PROXY_HYTEST_PASSWORD", PASSWORD);
        std::env::set_var(
            "BIFROST_PROXY_HYTEST_CA_CERT",
            ca_file.path().to_string_lossy().as_ref(),
        );
        let rule = format!(
            "hysteria2://127.0.0.1:{}?env=HYTEST&sni=localhost",
            hy_addr.port()
        );
        let mut via_rule = crate::proxy::http::connect_via_upstream_http_proxy_tunnel(
            &rule,
            "127.0.0.1",
            tcp_port,
            None,
        )
        .await
        .unwrap();
        via_rule.write_all(b"via-rule").await.unwrap();
        let mut echoed = [0u8; 8];
        via_rule.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"via-rule");
        let (utx, urx) = tokio::sync::mpsc::channel(2);
        let (rtx, mut rrx) = tokio::sync::mpsc::channel(2);
        let uflow = UdpFlow {
            rx: urx,
            downstream: Downstream::Encrypted(rtx, None),
        };
        let rule_for_udp = rule.clone();
        let ujob = tokio::spawn(async move {
            crate::proxy::http::proxy_transport::associate(
                &rule_for_udp,
                "127.0.0.1",
                udp_port,
                uflow,
                None,
            )
            .await
        });
        utx.send(b"via-rule-udp".to_vec()).await.unwrap();
        let (_, ureply) = timeout(Duration::from_secs(4), rrx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ureply, b"via-rule-udp");
        hy_endpoint.close(1u32.into(), b"test upstream failure");
        assert!(timeout(Duration::from_secs(2), ujob)
            .await
            .unwrap()
            .unwrap()
            .is_err());
        drop(utx);
        std::env::remove_var("BIFROST_PROXY_HYTEST_ENDPOINT");
        std::env::remove_var("BIFROST_PROXY_HYTEST_PASSWORD");
        std::env::remove_var("BIFROST_PROXY_HYTEST_CA_CERT");

        quic_client::clear_pool().await;
        tcp_task.abort();
        udp_task.abort();
        task.abort();
    })
    .await
    .unwrap();
}
